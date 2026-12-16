mod approvals;
mod attachments;
mod comments;
mod versions;

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use paraph_core::Role;
use serde_json::Value as JsonValue;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};
use sqlx::{QueryBuilder, Row, Sqlite};
use time::{Duration as TimeDuration, OffsetDateTime};
use tracing::warn;
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::links::LinkIndex as _;
use crate::store::versions::{
    history_error, BlockAuthor, CompactionVersion, VersionAuthor, VersionSummary,
};
use crate::store::{
    build_initial_doc_snapshot, build_sqlite_fts_query, clamp_audit_limit, clamp_list_limit,
    clamp_search_query, clamp_user_search_limit, format_rfc3339_utc, generate_slug, make_excerpt,
    normalize_tags, now_rfc3339_utc, parse_db_role, parse_rfc3339_utc, role_to_db_str,
    title_from_slug, validate_slug, validate_title, AuditLogEntry, AuditLogPage, AuditLogQuery,
    CompactionInput, CreateDocInput, CreateShareLinkInput, DocListPage, DocListQuery,
    DocMemberRecord, DocRecord, DocStatusFilter, FolderFilter, LoadedRoomState, NewAuditLog,
    PendingWalUpdate, ReviewStatus, SessionUserRecord, ShareLinkGrantLookup, ShareLinkLookup,
    ShareLinkRecord, TailUpdate, UserRecord, DEFAULT_OWNER_COLOR_INDEX, DEFAULT_OWNER_EMAIL,
    DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME,
};

static SQLITE_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/sqlite");

#[derive(Clone)]
pub struct SqliteStore {
    pub(crate) demo_history_limits: bool,
    pub(crate) write_pool: SqlitePool,
    pub(crate) read_pool: SqlitePool,
    /// Advisory lock file shared by `paraph serve` and `paraph git-sync`; `None` in memory.
    pub(crate) lock_path: Option<PathBuf>,
}

impl SqliteStore {
    pub async fn connect(url: &str) -> Result<Self, ServerError> {
        let opts = SqliteConnectOptions::from_str(url)
            .map_err(|e| ServerError::DbConnect {
                backend: "sqlite",
                message: e.to_string(),
            })?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let is_memory = is_memory_sqlite(url);
        let db_path = opts.get_filename().to_owned();

        let (write_pool, read_pool) = if is_memory {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .connect_with(opts)
                .await
                .map_err(|e| ServerError::DbConnect {
                    backend: "sqlite",
                    message: e.to_string(),
                })?;
            (pool.clone(), pool)
        } else {
            let write_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(10))
                .connect_with(opts.clone())
                .await
                .map_err(|e| ServerError::DbConnect {
                    backend: "sqlite",
                    message: e.to_string(),
                })?;

            Self::migrate(&write_pool).await?;

            let read_pool = SqlitePoolOptions::new()
                .max_connections(8)
                .acquire_timeout(Duration::from_secs(10))
                .connect_with(opts)
                .await
                .map_err(|e| ServerError::DbConnect {
                    backend: "sqlite",
                    message: e.to_string(),
                })?;
            (write_pool, read_pool)
        };

        if is_memory {
            Self::migrate(&write_pool).await?;
        }

        let store = Self {
            demo_history_limits: false,
            write_pool,
            read_pool,
            // Resolved after connecting, when the file exists, so every alias shares one lock.
            lock_path: (!is_memory).then(|| lock_path_for(&db_path)),
        };
        store.seed_default_owner().await?;
        Ok(store)
    }

    /// Opens an existing database without creating it, migrating it, or seeding it.
    pub async fn connect_read_only(url: &str) -> Result<Self, ServerError> {
        Self::connect_existing(url, true).await
    }

    pub(super) async fn connect_existing(url: &str, read_only: bool) -> Result<Self, ServerError> {
        let connect_error = |message: String| ServerError::DbConnect {
            backend: "sqlite",
            message,
        };
        let opts = SqliteConnectOptions::from_str(url)
            .map_err(|e| connect_error(e.to_string()))?
            .create_if_missing(false)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let raw_path =
            std::path::absolute(opts.get_filename()).map_err(|e| connect_error(e.to_string()))?;
        if is_memory_sqlite(url) || !raw_path.is_file() {
            return Err(connect_error(format!(
                "database {} does not exist. Check db.url",
                raw_path.display()
            )));
        }
        // Probe the canonical database's WAL sidecar (never an alias sidecar beside a symlink)
        // so closed databases stay immutable without creating -wal or -shm files on disk.
        let canonical = fs::canonicalize(&raw_path).unwrap_or(raw_path);
        let mut canonical_wal = canonical.as_os_str().to_owned();
        canonical_wal.push("-wal");
        let mut opts = opts.filename(&canonical);
        if read_only {
            opts = opts
                .read_only(true)
                .immutable(!Path::new(&canonical_wal).exists());
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(opts)
            .await
            .map_err(|e| connect_error(format!("{}: {e}", canonical.display())))?;
        Ok(Self {
            demo_history_limits: false,
            write_pool: pool.clone(),
            read_pool: pool,
            lock_path: None,
        })
    }

    /// Runs migrations, then indexes existing documents' links once. The index and its marker
    /// commit together, so an interrupted backfill reruns on the next start.
    async fn migrate(pool: &SqlitePool) -> Result<(), ServerError> {
        let query_error = |source| ServerError::DbQuery {
            context: "backfill document links",
            source,
        };
        SQLITE_MIGRATOR
            .run(pool)
            .await
            .map_err(|source| ServerError::DbMigrate {
                backend: "sqlite",
                source,
            })?;
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(query_error)?;
        let done: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backfill_markers WHERE name = ?1)")
                .bind(super::links::BACKFILL)
                .fetch_one(&mut *tx)
                .await
                .map_err(query_error)?;
        if !done {
            tx.rebuild_links().await?;
            sqlx::query("INSERT INTO backfill_markers (name, completed_at) VALUES (?1, ?2)")
                .bind(super::links::BACKFILL)
                .bind(now_rfc3339_utc())
                .execute(&mut *tx)
                .await
                .map_err(query_error)?;
        }
        tx.commit().await.map_err(query_error)
    }

    async fn seed_default_owner(&self) -> Result<(), ServerError> {
        let now = now_rfc3339_utc();
        sqlx::query(
            "INSERT INTO users (id, email, display_name, color_index, is_instance_admin, created_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT DO NOTHING",
        )
        .bind(DEFAULT_OWNER_ID.to_string())
        .bind(DEFAULT_OWNER_EMAIL)
        .bind(DEFAULT_OWNER_NAME)
        .bind(i64::from(DEFAULT_OWNER_COLOR_INDEX))
        .bind(now)
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "seed_default_owner",
            source,
        })?;
        Ok(())
    }

    pub async fn ping(&self) -> Result<(), ServerError> {
        sqlx::query_scalar::<_, i64>("SELECT 1")
            .fetch_one(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "ping",
                source,
            })?;
        Ok(())
    }

    // ---- Users & Sessions ----

    pub async fn upsert_oidc_user(
        &self,
        issuer: &str,
        subject: &str,
        email: &str,
        display_name: &str,
        avatar_url: Option<&str>,
        color_index: i16,
    ) -> Result<UserRecord, ServerError> {
        let email_norm = email.trim().to_ascii_lowercase();
        let now = now_rfc3339_utc();

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_oidc_user begin",
                source,
            })?;

        let existing_by_oidc: Option<String> =
            sqlx::query_scalar("SELECT id FROM users WHERE oidc_issuer = ?1 AND oidc_subject = ?2")
                .bind(issuer)
                .bind(subject)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|source| ServerError::DbQuery {
                    context: "upsert_oidc_user lookup oidc",
                    source,
                })?;

        let user_id_str = if let Some(id_str) = existing_by_oidc {
            let upd = sqlx::query(
                "UPDATE users
                 SET email = ?1, display_name = ?2, avatar_url = ?3, last_seen_at = ?4
                 WHERE id = ?5",
            )
            .bind(&email_norm)
            .bind(display_name)
            .bind(avatar_url)
            .bind(&now)
            .bind(&id_str)
            .execute(&mut *tx)
            .await;
            if let Err(err) = upd {
                if is_unique_violation(&err) {
                    return Err(ServerError::Forbidden {
                        code: "OIDC_EMAIL_CONFLICT",
                        message: "an account with this email already exists with a different authentication method".to_owned(),
                    });
                }
                return Err(ServerError::DbQuery {
                    context: "upsert_oidc_user update oidc",
                    source: err,
                });
            }
            id_str
        } else {
            let existing_by_email = sqlx::query(
                "SELECT id, oidc_issuer, oidc_subject, is_instance_admin, password_hash
                 FROM users
                 WHERE lower(email) = lower(?1)",
            )
            .bind(&email_norm)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_oidc_user lookup email",
                source,
            })?;

            if let Some(row) = existing_by_email {
                let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
                    context: "upsert_oidc_user existing id",
                    source,
                })?;
                let existing_issuer: Option<String> =
                    row.try_get("oidc_issuer")
                        .map_err(|source| ServerError::DbQuery {
                            context: "upsert_oidc_user existing oidc_issuer",
                            source,
                        })?;
                let existing_subject: Option<String> =
                    row.try_get("oidc_subject")
                        .map_err(|source| ServerError::DbQuery {
                            context: "upsert_oidc_user existing oidc_subject",
                            source,
                        })?;
                let is_admin: i64 =
                    row.try_get("is_instance_admin")
                        .map_err(|source| ServerError::DbQuery {
                            context: "upsert_oidc_user existing is_instance_admin",
                            source,
                        })?;
                let password_hash: Option<String> =
                    row.try_get("password_hash")
                        .map_err(|source| ServerError::DbQuery {
                            context: "upsert_oidc_user existing password_hash",
                            source,
                        })?;

                if existing_issuer.is_some()
                    || existing_subject.is_some()
                    || is_admin != 0
                    || password_hash.is_some()
                {
                    return Err(ServerError::Forbidden {
                        code: "OIDC_EMAIL_CONFLICT",
                        message: "an account with this email already exists with a different authentication method".to_owned(),
                    });
                }

                let linked = sqlx::query(
                    "UPDATE users
                     SET oidc_issuer = ?1,
                         oidc_subject = ?2,
                         display_name = ?3,
                         avatar_url = COALESCE(?4, avatar_url),
                         last_seen_at = ?5
                     WHERE id = ?6
                       AND oidc_issuer IS NULL
                       AND oidc_subject IS NULL
                       AND is_instance_admin = 0
                       AND password_hash IS NULL",
                )
                .bind(issuer)
                .bind(subject)
                .bind(display_name)
                .bind(avatar_url)
                .bind(&now)
                .bind(&id_str)
                .execute(&mut *tx)
                .await
                .map_err(|source| ServerError::DbQuery {
                    context: "upsert_oidc_user link email",
                    source,
                })?;
                if linked.rows_affected() == 0 {
                    return Err(ServerError::Forbidden {
                        code: "OIDC_EMAIL_CONFLICT",
                        message: "an account with this email already exists with a different authentication method".to_owned(),
                    });
                }
                id_str
            } else {
                let id_str = Uuid::now_v7().to_string();
                let ins = sqlx::query(
                    "INSERT INTO users
                        (id, oidc_issuer, oidc_subject, email, display_name, avatar_url, color_index, is_instance_admin, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)",
                )
                .bind(&id_str)
                .bind(issuer)
                .bind(subject)
                .bind(&email_norm)
                .bind(display_name)
                .bind(avatar_url)
                .bind(i64::from(color_index.rem_euclid(8)))
                .bind(&now)
                .execute(&mut *tx)
                .await;
                if let Err(err) = ins {
                    if is_unique_violation(&err) {
                        return Err(ServerError::Forbidden {
                            code: "OIDC_EMAIL_CONFLICT",
                            message: "an account with this email already exists with a different authentication method".to_owned(),
                        });
                    }
                    return Err(ServerError::DbQuery {
                        context: "upsert_oidc_user insert",
                        source: err,
                    });
                }
                id_str
            }
        };

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "upsert_oidc_user commit",
            source,
        })?;

        let uid = parse_uuid_str(&user_id_str, "upsert_oidc_user id")?;
        self.get_user_by_id(uid)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                code: "USER_NOT_FOUND",
                message: format!("user '{uid}' not found after upsert"),
            })
    }

    pub async fn upsert_local_admin(
        &self,
        email: &str,
        display_name: &str,
        password_hash: &str,
        color_index: i16,
    ) -> Result<UserRecord, ServerError> {
        let email_norm = email.trim().to_ascii_lowercase();
        let now = now_rfc3339_utc();

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_local_admin begin",
                source,
            })?;

        let existing = sqlx::query(
            "SELECT id, oidc_issuer, oidc_subject
             FROM users
             WHERE lower(email) = lower(?1)",
        )
        .bind(&email_norm)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "upsert_local_admin lookup",
            source,
        })?;

        let user_id_str = if let Some(row) = existing {
            let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
                context: "upsert_local_admin existing id",
                source,
            })?;
            let existing_issuer: Option<String> =
                row.try_get("oidc_issuer")
                    .map_err(|source| ServerError::DbQuery {
                        context: "upsert_local_admin existing oidc_issuer",
                        source,
                    })?;
            let existing_subject: Option<String> =
                row.try_get("oidc_subject")
                    .map_err(|source| ServerError::DbQuery {
                        context: "upsert_local_admin existing oidc_subject",
                        source,
                    })?;
            if existing_issuer.is_some() || existing_subject.is_some() {
                return Err(ServerError::Forbidden {
                    code: "LOCAL_ADMIN_EMAIL_CONFLICT",
                    message: "cannot bootstrap local admin for an email already bound to an OIDC identity".to_owned(),
                });
            }

            let updated = sqlx::query(
                "UPDATE users
                 SET password_hash = ?1, is_instance_admin = 1
                 WHERE id = ?2
                   AND oidc_issuer IS NULL
                   AND oidc_subject IS NULL",
            )
            .bind(password_hash)
            .bind(&id_str)
            .execute(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_local_admin update",
                source,
            })?;
            if updated.rows_affected() == 0 {
                return Err(ServerError::Forbidden {
                    code: "LOCAL_ADMIN_EMAIL_CONFLICT",
                    message: "cannot bootstrap local admin for an email already bound to an OIDC identity".to_owned(),
                });
            }
            id_str
        } else {
            let id_str = Uuid::now_v7().to_string();
            let ins = sqlx::query(
                "INSERT INTO users
                    (id, email, display_name, color_index, is_instance_admin, password_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
            )
            .bind(&id_str)
            .bind(&email_norm)
            .bind(display_name)
            .bind(i64::from(color_index.rem_euclid(8)))
            .bind(password_hash)
            .bind(&now)
            .execute(&mut *tx)
            .await;
            if let Err(err) = ins {
                if is_unique_violation(&err) {
                    return Err(ServerError::Forbidden {
                        code: "LOCAL_ADMIN_EMAIL_CONFLICT",
                        message: "cannot bootstrap local admin for an email already bound to another account".to_owned(),
                    });
                }
                return Err(ServerError::DbQuery {
                    context: "upsert_local_admin insert",
                    source: err,
                });
            }
            id_str
        };

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "upsert_local_admin commit",
            source,
        })?;

        let uid = parse_uuid_str(&user_id_str, "upsert_local_admin id")?;
        self.get_user_by_id(uid)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                code: "USER_NOT_FOUND",
                message: format!("admin user '{uid}' not found after upsert"),
            })
    }

    pub async fn get_user_by_id(&self, user_id: Uuid) -> Result<Option<UserRecord>, ServerError> {
        let row = sqlx::query(
            "SELECT id, email, display_name, avatar_url, color_index, is_instance_admin,
                    oidc_issuer, oidc_subject
             FROM users
             WHERE id = ?1",
        )
        .bind(user_id.to_string())
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_user_by_id",
            source,
        })?;

        row.map(row_to_user_record).transpose()
    }

    pub async fn get_user_with_password_by_email(
        &self,
        email: &str,
    ) -> Result<Option<(UserRecord, Option<String>)>, ServerError> {
        let email_norm = email.trim().to_ascii_lowercase();
        let row = sqlx::query(
            "SELECT id, email, display_name, avatar_url, color_index, is_instance_admin,
                    oidc_issuer, oidc_subject, password_hash
             FROM users
             WHERE lower(email) = lower(?1)",
        )
        .bind(&email_norm)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_user_with_password_by_email",
            source,
        })?;

        match row {
            Some(r) => {
                let hash: Option<String> =
                    r.try_get("password_hash")
                        .map_err(|source| ServerError::DbQuery {
                            context: "decode password_hash",
                            source,
                        })?;
                let user = row_to_user_record(r)?;
                Ok(Some((user, hash)))
            }
            None => Ok(None),
        }
    }

    pub async fn search_users(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<UserRecord>, ServerError> {
        let trimmed = query.trim();
        let capped_limit = clamp_user_search_limit(limit);
        let rows = if trimmed.is_empty() {
            sqlx::query(
                "SELECT id, email, display_name, avatar_url, color_index, is_instance_admin,
                        oidc_issuer, oidc_subject
                 FROM users
                 WHERE id != ?1
                 ORDER BY display_name ASC, email ASC
                 LIMIT ?2",
            )
            .bind(DEFAULT_OWNER_ID.to_string())
            .bind(capped_limit)
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "search_users all",
                source,
            })?
        } else {
            let needle = clamp_search_query(trimmed);
            sqlx::query(
                "SELECT id, email, display_name, avatar_url, color_index, is_instance_admin,
                        oidc_issuer, oidc_subject
                 FROM users
                 WHERE id != ?1
                   AND (instr(lower(email), lower(?2)) > 0 OR instr(lower(display_name), lower(?2)) > 0)
                 ORDER BY display_name ASC, email ASC
                 LIMIT ?3",
            )
            .bind(DEFAULT_OWNER_ID.to_string())
            .bind(&needle)
            .bind(capped_limit)
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "search_users filtered",
                source,
            })?
        };

        rows.into_iter().map(row_to_user_record).collect()
    }

    pub async fn create_session(
        &self,
        token_hash: &[u8],
        user_id: Uuid,
        ip_addr: Option<&str>,
        user_agent: Option<&str>,
        expires_at: OffsetDateTime,
    ) -> Result<(), ServerError> {
        let now = now_rfc3339_utc();
        let exp_str = format_rfc3339_utc(expires_at);
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, ip_addr, user_agent, created_at, last_active_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
        )
        .bind(token_hash)
        .bind(user_id.to_string())
        .bind(ip_addr)
        .bind(user_agent)
        .bind(&now)
        .bind(&exp_str)
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "create_session",
            source,
        })?;
        Ok(())
    }

    pub async fn get_session_user(
        &self,
        token_hash: &[u8],
        sliding_ttl_days: u64,
    ) -> Result<Option<SessionUserRecord>, ServerError> {
        let now_dt = OffsetDateTime::now_utc();
        let now_str = format_rfc3339_utc(now_dt);

        let row = sqlx::query(
            "SELECT u.id, u.email, u.display_name, u.avatar_url, u.color_index, u.is_instance_admin,
                    u.oidc_issuer, u.oidc_subject, s.last_active_at, s.expires_at
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = ?1
               AND s.revoked_at IS NULL
               AND s.expires_at > ?2",
        )
        .bind(token_hash)
        .bind(&now_str)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_session_user",
            source,
        })?;

        let Some(r) = row else {
            return Ok(None);
        };
        let last_active_raw: String =
            r.try_get("last_active_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "get_session_user last_active_at",
                    source,
                })?;
        let expires_raw: String =
            r.try_get("expires_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "get_session_user expires_at",
                    source,
                })?;
        let mut session_expires_at = parse_rfc3339_utc(&expires_raw)?;
        let user = row_to_user_record(r)?;

        let should_touch = parse_rfc3339_utc(&last_active_raw)
            .map(|dt| now_dt - dt >= TimeDuration::minutes(5))
            .unwrap_or(true);
        let mut slid = false;
        if should_touch {
            let new_exp_dt = now_dt + TimeDuration::days(sliding_ttl_days as i64);
            let new_exp = format_rfc3339_utc(new_exp_dt);
            match sqlx::query(
                "UPDATE sessions SET last_active_at = ?1, expires_at = ?2 WHERE token_hash = ?3 AND revoked_at IS NULL",
            )
            .bind(&now_str)
            .bind(&new_exp)
            .bind(token_hash)
            .execute(&self.write_pool)
            .await
            {
                Ok(res) => {
                    if res.rows_affected() > 0 {
                        slid = true;
                        session_expires_at = new_exp_dt;
                    }
                }
                Err(err) => {
                    warn!(user_id = %user.id, error = %err, "failed to slide SQLite session expiry");
                }
            }
        }

        Ok(Some(SessionUserRecord {
            user,
            slid,
            session_expires_at,
        }))
    }

    pub async fn lookup_active_session(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<(UserRecord, OffsetDateTime)>, ServerError> {
        let now_str = now_rfc3339_utc();
        let row = sqlx::query(
            "SELECT u.id, u.email, u.display_name, u.avatar_url, u.color_index, u.is_instance_admin,
                    u.oidc_issuer, u.oidc_subject, s.expires_at
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = ?1
               AND s.revoked_at IS NULL
               AND s.expires_at > ?2",
        )
        .bind(token_hash)
        .bind(&now_str)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_active_session",
            source,
        })?;

        let Some(r) = row else {
            return Ok(None);
        };
        let expires_raw: String =
            r.try_get("expires_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "lookup_active_session expires_at",
                    source,
                })?;
        let expires_at = parse_rfc3339_utc(&expires_raw)?;
        let user = row_to_user_record(r)?;
        Ok(Some((user, expires_at)))
    }

    pub async fn revoke_session(&self, token_hash: &[u8]) -> Result<bool, ServerError> {
        let now = now_rfc3339_utc();
        let res = sqlx::query(
            "UPDATE sessions SET revoked_at = ?1 WHERE token_hash = ?2 AND revoked_at IS NULL",
        )
        .bind(&now)
        .bind(token_hash)
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "revoke_session",
            source,
        })?;
        Ok(res.rows_affected() > 0)
    }

    // ---- Documents ----

    pub async fn create_doc(&self, input: CreateDocInput) -> Result<DocRecord, ServerError> {
        self.create_doc_with_snapshot(
            Uuid::now_v7(),
            input,
            build_initial_doc_snapshot(None, usize::MAX)?,
        )
        .await
    }
    pub(crate) async fn create_doc_with_snapshot(
        &self,
        id: Uuid,
        input: CreateDocInput,
        initial: super::InitialDocSnapshot,
    ) -> Result<DocRecord, ServerError> {
        let title = match input.title {
            Some(raw) => validate_title(&raw)?,
            None => "Untitled".to_owned(),
        };
        let tags = normalize_tags(&input.tags)?;
        let slug = match input.slug {
            Some(raw) => validate_slug(&raw)?,
            None => generate_slug(&title, id),
        };
        let owner_id = input.owner_id.unwrap_or(DEFAULT_OWNER_ID);
        let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned());

        let now = now_rfc3339_utc();
        let id_str = id.to_string();
        let owner_str = owner_id.to_string();

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "create_doc begin",
                source,
            })?;

        if let Some(team_id) = input.team_id {
            let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM teams t JOIN users u ON u.id=?2 WHERE t.id=?1 AND (u.is_instance_admin OR EXISTS(SELECT 1 FROM team_members m WHERE m.team_id=t.id AND m.user_id=u.id)))")
                .bind(team_id.to_string()).bind(owner_id.to_string()).fetch_one(&mut *tx).await.map_err(super::team_db_error)?;
            if !allowed {
                return Err(ServerError::Forbidden {
                    code: "TEAM_MEMBERSHIP_REQUIRED",
                    message: "team membership is required".into(),
                });
            }
        }

        let insert_res = sqlx::query(
            "INSERT INTO docs (id, slug, title, owner_id, tags, content_md, created_at, updated_at, team_id, folder_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9)",
        )
        .bind(&id_str)
        .bind(&slug)
        .bind(&title)
        .bind(&owner_str)
        .bind(&tags_json)
        .bind(&initial.content_md)
        .bind(&now)
        .bind(input.team_id.map(|id| id.to_string()))
        .bind(input.folder_id.map(|id| id.to_string()))
        .execute(&mut *tx)
        .await;

        if let Err(err) = insert_res {
            if is_unique_violation(&err) {
                return Err(ServerError::SlugConflict(slug));
            }
            return Err(ServerError::DbQuery {
                context: "create_doc insert docs",
                source: err,
            });
        }

        if let Some(team_id) = input.team_id {
            sqlx::query("INSERT INTO doc_team_grants(doc_id,team_id,role,added_by) VALUES ($1,$2,'edit',$3)")
                .bind(id.to_string()).bind(team_id.to_string()).bind(owner_id.to_string()).execute(&mut *tx).await.map_err(super::team_db_error)?;
        }

        sqlx::query(
            "INSERT INTO doc_snapshots
                (doc_id, snapshot_epoch, last_seq, version_vector, frontiers, snapshot_blob, byte_size, updated_at)
             VALUES (?1, 0, 0, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&id_str)
        .bind(&initial.version_vector)
        .bind(&initial.frontiers)
        .bind(&initial.snapshot_blob)
        .bind(initial.snapshot_blob.len() as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "create_doc insert doc_snapshots",
            source,
        })?;
        super::links::refresh_sqlite(&mut tx, id, &initial.content_md).await?;

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "create_doc commit",
            source,
        })?;

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    pub async fn get_doc_by_id(&self, id: Uuid) -> Result<Option<DocRecord>, ServerError> {
        Self::read_doc_by_id(&self.read_pool, id).await
    }
    async fn read_doc_by_id<'a>(
        executor: impl sqlx::Executor<'a, Database = Sqlite>,
        id: Uuid,
    ) -> Result<Option<DocRecord>, ServerError> {
        let row = sqlx::query(
            "SELECT d.id, d.slug, d.title, d.tags, d.review_status, d.restore_epoch,
                    d.open_suggestions_count, d.open_comments_count, d.content_md,
                    d.team_id, (SELECT slug FROM teams WHERE id=d.team_id) AS team_slug,
                    (SELECT name FROM teams WHERE id=d.team_id) AS team_name, d.owner_id, u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at, d.folder_id
             FROM docs d
             JOIN users u ON u.id = d.owner_id
             WHERE d.id = ?1",
        )
        .bind(id.to_string())
        .fetch_optional(executor)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_doc_by_id",
            source,
        })?;

        row.map(row_to_doc_record).transpose()
    }

    pub async fn get_doc_by_slug(&self, slug: &str) -> Result<Option<DocRecord>, ServerError> {
        let row = sqlx::query(
            "SELECT d.id, d.slug, d.title, d.tags, d.review_status, d.restore_epoch,
                    d.open_suggestions_count, d.open_comments_count, d.content_md,
                    d.team_id, (SELECT slug FROM teams WHERE id=d.team_id) AS team_slug,
                    (SELECT name FROM teams WHERE id=d.team_id) AS team_name, d.owner_id, u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at, d.folder_id
             FROM docs d
             JOIN users u ON u.id = d.owner_id
             WHERE d.slug = ?1",
        )
        .bind(slug)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_doc_by_slug",
            source,
        })?;

        row.map(row_to_doc_record).transpose()
    }

    pub async fn get_or_create_doc_by_slug(&self, slug: &str) -> Result<DocRecord, ServerError> {
        let clean_slug = validate_slug(slug)?;
        if let Some(existing) = self.get_doc_by_slug(&clean_slug).await? {
            if existing.trashed_at.is_some() {
                return Err(ServerError::DocTrashed(clean_slug));
            }
            return Ok(existing);
        }

        let created = self
            .create_doc(CreateDocInput {
                team_id: None,
                title: Some(title_from_slug(&clean_slug)),
                tags: Vec::new(),
                slug: Some(clean_slug.clone()),
                owner_id: None,
                folder_id: None,
            })
            .await;

        match created {
            Ok(doc) => Ok(doc),
            Err(ServerError::SlugConflict(_)) => {
                let existing = self
                    .get_doc_by_slug(&clean_slug)
                    .await?
                    .ok_or_else(|| ServerError::DocNotFound(clean_slug.clone()))?;
                if existing.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(clean_slug));
                }
                Ok(existing)
            }
            Err(err) => Err(err),
        }
    }

    pub async fn list_docs(&self, query: &DocListQuery) -> Result<DocListPage, ServerError> {
        let user_id_str = query.user_id.map(|u| u.to_string());
        let available_tags = self
            .list_available_tags(user_id_str.as_deref(), query)
            .await?;
        let trimmed_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let trimmed_tag = query
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = clamp_list_limit(query.limit);
        let offset = i64::from(query.offset);

        let fts_expr = if query.status != DocStatusFilter::Trash {
            match trimmed_q {
                Some(raw) => match build_sqlite_fts_query(raw) {
                    Some(expr) => Some(expr),
                    None => {
                        return Ok(DocListPage {
                            items: Vec::new(),
                            total: 0,
                            available_tags,
                        });
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let trash_q: Option<String> = if query.status == DocStatusFilter::Trash {
            trimmed_q.map(clamp_search_query)
        } else {
            None
        };

        let mut count_qb: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new("SELECT COUNT(*) FROM docs d ");
        if fts_expr.is_some() {
            count_qb.push("INNER JOIN docs_fts ON docs_fts.rowid = d.rowid ");
        }
        append_sqlite_filters(
            &mut count_qb,
            query,
            trimmed_tag,
            fts_expr.as_deref(),
            trash_q.as_deref(),
            user_id_str.as_deref(),
        );
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_docs count",
                source,
            })?;

        let mut list_qb: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "SELECT d.id, d.slug, d.title, d.tags, d.review_status, d.restore_epoch,
                    d.open_suggestions_count, d.open_comments_count, d.content_md,
                    d.team_id, (SELECT slug FROM teams WHERE id=d.team_id) AS team_slug,
                    (SELECT name FROM teams WHERE id=d.team_id) AS team_name, d.owner_id, u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at, d.folder_id, ",
        );
        if user_id_str.is_some() {
            list_qb
                .push(include_str!("member_role.sql"))
                .push(" AS effective_role ");
        } else {
            list_qb.push("'owner' AS effective_role ");
        }
        list_qb.push("FROM docs d JOIN users u ON u.id = d.owner_id ");
        if let Some(uid) = user_id_str.as_deref() {
            list_qb.push("JOIN users viewer ON viewer.id = ");
            list_qb.push_bind(uid);
            list_qb.push(" ");
        }
        if fts_expr.is_some() {
            list_qb.push("INNER JOIN docs_fts ON docs_fts.rowid = d.rowid ");
        }
        append_sqlite_filters(
            &mut list_qb,
            query,
            trimmed_tag,
            fts_expr.as_deref(),
            trash_q.as_deref(),
            user_id_str.as_deref(),
        );
        if fts_expr.is_some() {
            list_qb.push(" ORDER BY bm25(docs_fts, 2.0, 1.0) ASC, d.updated_at DESC ");
        } else {
            list_qb.push(" ORDER BY d.updated_at DESC ");
        }
        list_qb.push(" LIMIT ");
        list_qb.push_bind(limit);
        list_qb.push(" OFFSET ");
        list_qb.push_bind(offset);

        let rows = list_qb
            .build()
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_docs select",
                source,
            })?;

        let items = rows
            .into_iter()
            .map(row_to_doc_record)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(DocListPage {
            items,
            total,
            available_tags,
        })
    }

    async fn list_available_tags(
        &self,
        user_id: Option<&str>,
        query: &DocListQuery,
    ) -> Result<Vec<String>, ServerError> {
        let rows: Vec<String> = if let Some(uid) = user_id {
            sqlx::query_scalar(
                "SELECT DISTINCT je.value
                 FROM docs d, json_each(d.tags) je
                 WHERE d.trashed_at IS NULL
                   AND (d.owner_id = ?1 OR EXISTS (SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = ?1)
                        OR EXISTS (SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id = g.team_id
                                   WHERE g.doc_id = d.id AND tm.user_id = ?1))
                   AND (?2 IS NULL OR d.id=?2)
                   AND (?3 IS NULL OR d.team_id=?3 OR EXISTS (SELECT 1 FROM doc_team_grants g WHERE g.doc_id=d.id AND g.team_id=?3))
                 ORDER BY je.value ASC",
            )
            .bind(uid)
            .bind(query.token_doc_id.map(|id|id.to_string()))
            .bind(query.token_team_id.map(|id|id.to_string()))
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_available_tags scoped",
                source,
            })?
        } else {
            sqlx::query_scalar(
                "SELECT DISTINCT je.value
                 FROM docs d, json_each(d.tags) je
                 WHERE d.trashed_at IS NULL
                 ORDER BY je.value ASC",
            )
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_available_tags",
                source,
            })?
        };
        Ok(rows)
    }

    pub(crate) async fn update_doc_meta(
        &self,
        id: Uuid,
        changes: super::DocMetaChanges,
    ) -> Result<(DocRecord, Option<bool>), ServerError> {
        let super::DocMetaChanges {
            title,
            tags,
            trashed,
            folder,
        } = changes;
        let next_title = title.as_deref().map(validate_title).transpose()?;
        let next_tags = tags.as_deref().map(normalize_tags).transpose()?;
        let next_tags_json = next_tags
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| ServerError::DbQuery {
                context: "update_doc_meta encode tags",
                source: sqlx::Error::Decode(Box::new(err)),
            })?;
        let now = now_rfc3339_utc();

        let db_error = |source| ServerError::DbQuery {
            context: "update_doc_meta",
            source,
        };
        let mut tx = self
            .write_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let was_trashed: bool =
            sqlx::query_scalar("SELECT trashed_at IS NOT NULL FROM docs WHERE id=$1")
                .bind(id.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?
                .ok_or_else(|| ServerError::DocNotFound(id.to_string()))?;
        if was_trashed
            && trashed != Some(false)
            && (trashed.is_none() || title.is_some() || tags.is_some() || folder.is_some())
        {
            return Err(ServerError::DocTrashed(id.to_string()));
        }
        sqlx::query(
            "UPDATE docs
             SET title = COALESCE(?1, title),
                 tags = COALESCE(?2, tags),
                 trashed_at = CASE WHEN ?5 IS NULL THEN trashed_at WHEN ?5 THEN COALESCE(trashed_at,?3) ELSE NULL END,
                 folder_id = CASE WHEN ?6 THEN ?7 ELSE folder_id END,
                 updated_at = ?3
             WHERE id = ?4",
        )
        .bind(&next_title)
        .bind(&next_tags_json)
        .bind(&now)
        .bind(id.to_string())
        .bind(trashed)
        .bind(folder.is_some())
        .bind(folder.flatten().map(|id| id.to_string()))
        .execute(&mut *tx)
        .await.map_err(db_error)?;
        let doc = Self::read_doc_by_id(&mut *tx, id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))?;
        tx.commit().await.map_err(db_error)?;
        Ok((doc, trashed.filter(|now| *now != was_trashed)))
    }

    pub async fn set_review_status(
        &self,
        id: Uuid,
        status: ReviewStatus,
    ) -> Result<DocRecord, ServerError> {
        let now = now_rfc3339_utc();
        let res = sqlx::query("UPDATE docs SET review_status = ?1, updated_at = ?2 WHERE id = ?3")
            .bind(status.as_str())
            .bind(&now)
            .bind(id.to_string())
            .execute(&self.write_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "set_review_status",
                source,
            })?;

        if res.rows_affected() == 0 {
            return Err(ServerError::DocNotFound(id.to_string()));
        }

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    pub async fn trash_doc(&self, id: Uuid) -> Result<DocRecord, ServerError> {
        let now = now_rfc3339_utc();
        let res = sqlx::query(
            "UPDATE docs
             SET trashed_at = COALESCE(trashed_at, ?1), updated_at = ?1
             WHERE id = ?2",
        )
        .bind(&now)
        .bind(id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "trash_doc",
            source,
        })?;

        if res.rows_affected() == 0 {
            return Err(ServerError::DocNotFound(id.to_string()));
        }

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    pub async fn restore_doc(&self, id: Uuid) -> Result<DocRecord, ServerError> {
        let now = now_rfc3339_utc();
        let res = sqlx::query(
            "UPDATE docs
             SET trashed_at = NULL, updated_at = ?1
             WHERE id = ?2",
        )
        .bind(&now)
        .bind(id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "restore_doc",
            source,
        })?;

        if res.rows_affected() == 0 {
            return Err(ServerError::DocNotFound(id.to_string()));
        }

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    // ---- Doc Members & Share Links ----

    pub async fn get_doc_member_role(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Role>, ServerError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            include_str!("member_role.sql"),
            " AS role FROM docs d JOIN users viewer ON viewer.id = ?2 WHERE d.id = ?1"
        ))
        .bind(doc_id.to_string())
        .bind(user_id.to_string())
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_doc_member_role",
            source,
        })?;

        let Some(r) = row else {
            return Ok(None);
        };
        let role_opt: Option<String> =
            r.try_get("role").map_err(|source| ServerError::DbQuery {
                context: "decode member role",
                source,
            })?;
        role_opt.as_deref().map(parse_db_role).transpose()
    }

    pub async fn list_doc_members(
        &self,
        doc_id: Uuid,
    ) -> Result<Vec<DocMemberRecord>, ServerError> {
        let doc_id_str = doc_id.to_string();
        let owner_row = sqlx::query(
            "SELECT d.id AS doc_id, u.id AS user_id, u.email, u.display_name, u.avatar_url,
                    u.color_index, d.created_at
             FROM docs d
             JOIN users u ON u.id = d.owner_id
             WHERE d.id = ?1",
        )
        .bind(&doc_id_str)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "list_doc_members owner",
            source,
        })?
        .ok_or_else(|| ServerError::DocNotFound(doc_id_str.clone()))?;

        let owner_id_str: String =
            owner_row
                .try_get("user_id")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner user_id",
                    source,
                })?;
        let owner_color: i64 =
            owner_row
                .try_get("color_index")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner color",
                    source,
                })?;
        let mut out = vec![DocMemberRecord {
            doc_id,
            user_id: parse_uuid_str(&owner_id_str, "owner user_id")?,
            email: owner_row
                .try_get("email")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner email",
                    source,
                })?,
            display_name: owner_row.try_get("display_name").map_err(|source| {
                ServerError::DbQuery {
                    context: "decode owner display_name",
                    source,
                }
            })?,
            avatar_url: owner_row
                .try_get("avatar_url")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner avatar_url",
                    source,
                })?,
            color_index: owner_color as i16,
            role: Role::Owner,
            is_owner: true,
            created_at: owner_row
                .try_get("created_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner created_at",
                    source,
                })?,
        }];

        let member_rows = sqlx::query(
            "SELECT m.doc_id, m.user_id, m.role, m.created_at,
                    u.email, u.display_name, u.avatar_url, u.color_index
             FROM doc_members m
             JOIN users u ON u.id = m.user_id
             WHERE m.doc_id = ?1 AND m.user_id != ?2
             ORDER BY m.created_at ASC",
        )
        .bind(&doc_id_str)
        .bind(&owner_id_str)
        .fetch_all(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "list_doc_members rows",
            source,
        })?;

        for row in member_rows {
            out.push(row_to_doc_member_record(row)?);
        }
        Ok(out)
    }

    pub(super) async fn upsert_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
        role: Role,
        added_by: Uuid,
        if_missing: bool,
    ) -> Result<(DocMemberRecord, bool), ServerError> {
        if role == Role::Owner {
            return Err(ServerError::InvalidInput {
                code: "INVALID_ROLE",
                message: "cannot assign owner role via document members; choose view, comment, suggest, or edit".to_owned(),
            });
        }
        let doc = self
            .get_doc_by_id(doc_id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;
        if doc.trashed_at.is_some() {
            return Err(ServerError::DocTrashed(doc_id.to_string()));
        }
        if doc.owner_id == user_id && !if_missing {
            return Err(ServerError::InvalidInput {
                code: "CANNOT_MODIFY_OWNER",
                message: "cannot change the document owner's membership role".to_owned(),
            });
        }
        let user = self
            .get_user_by_id(user_id)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                code: "USER_NOT_FOUND",
                message: format!("user '{user_id}' was not found"),
            })?;
        if doc.owner_id == user_id {
            return Ok((DocMemberRecord::owner(doc, user), false));
        }

        let now = now_rfc3339_utc();
        let res = sqlx::query(
            "INSERT INTO doc_members (doc_id, user_id, role, added_by, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5
             WHERE EXISTS (SELECT 1 FROM docs d WHERE d.id = ?1 AND d.trashed_at IS NULL)
             ON CONFLICT (doc_id, user_id) DO UPDATE SET
                 role = excluded.role,
                 added_by = excluded.added_by
             WHERE NOT ?6 AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL)",
        )
        .bind(doc_id.to_string())
        .bind(user_id.to_string())
        .bind(role_to_db_str(role))
        .bind(added_by.to_string())
        .bind(&now)
        .bind(if_missing)
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "upsert_doc_member",
            source,
        })?;
        if res.rows_affected() == 0 {
            return Err(match self.get_doc_by_id(doc_id).await? {
                Some(d) if d.trashed_at.is_some() => ServerError::DocTrashed(doc_id.to_string()),
                None => ServerError::DocNotFound(doc_id.to_string()),
                Some(_) if if_missing => {
                    return self
                        .fetch_single_doc_member(doc_id, user_id)
                        .await?
                        .ok_or_else(|| ServerError::NotFound {
                            code: "MEMBER_NOT_FOUND",
                            message: format!("member '{user_id}' was removed during the grant"),
                        })
                        .map(|member| (member, false));
                }
                Some(_) => ServerError::DocTrashed(doc_id.to_string()),
            });
        }

        self.fetch_single_doc_member(doc_id, user_id)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                code: "MEMBER_NOT_FOUND",
                message: format!("member '{user_id}' not found after upsert"),
            })
            .map(|member| (member, true))
    }

    pub async fn update_doc_member_role(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
        role: Role,
    ) -> Result<DocMemberRecord, ServerError> {
        if role == Role::Owner {
            return Err(ServerError::InvalidInput {
                code: "INVALID_ROLE",
                message: "cannot assign owner role via document members; choose view, comment, suggest, or edit".to_owned(),
            });
        }
        let doc = self
            .get_doc_by_id(doc_id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;
        if doc.trashed_at.is_some() {
            return Err(ServerError::DocTrashed(doc_id.to_string()));
        }
        if doc.owner_id == user_id {
            return Err(ServerError::InvalidInput {
                code: "CANNOT_MODIFY_OWNER",
                message: "cannot change the document owner's membership role".to_owned(),
            });
        }

        let res = sqlx::query(
            "UPDATE doc_members
             SET role = ?1
             WHERE doc_id = ?2 AND user_id = ?3
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL)",
        )
        .bind(role_to_db_str(role))
        .bind(doc_id.to_string())
        .bind(user_id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "update_doc_member_role",
            source,
        })?;

        if res.rows_affected() == 0 {
            if let Some(d) = self.get_doc_by_id(doc_id).await? {
                if d.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(doc_id.to_string()));
                }
            } else {
                return Err(ServerError::DocNotFound(doc_id.to_string()));
            }
            return Err(ServerError::NotFound {
                code: "MEMBER_NOT_FOUND",
                message: format!("member '{user_id}' is not a member of document '{doc_id}'"),
            });
        }

        self.fetch_single_doc_member(doc_id, user_id)
            .await?
            .ok_or_else(|| ServerError::NotFound {
                code: "MEMBER_NOT_FOUND",
                message: format!("member '{user_id}' not found"),
            })
    }

    pub async fn remove_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, ServerError> {
        let doc = self
            .get_doc_by_id(doc_id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;
        if doc.trashed_at.is_some() {
            return Err(ServerError::DocTrashed(doc_id.to_string()));
        }
        if doc.owner_id == user_id {
            return Err(ServerError::InvalidInput {
                code: "CANNOT_REMOVE_OWNER",
                message: "cannot remove the document owner from document access".to_owned(),
            });
        }

        let res = sqlx::query(
            "DELETE FROM doc_members
             WHERE doc_id = ?1 AND user_id = ?2
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL)",
        )
        .bind(doc_id.to_string())
        .bind(user_id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "remove_doc_member",
            source,
        })?;
        if res.rows_affected() == 0 {
            if let Some(d) = self.get_doc_by_id(doc_id).await? {
                if d.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(doc_id.to_string()));
                }
            } else {
                return Err(ServerError::DocNotFound(doc_id.to_string()));
            }
        }
        Ok(res.rows_affected() > 0)
    }

    async fn fetch_single_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<DocMemberRecord>, ServerError> {
        let row = sqlx::query(
            "SELECT m.doc_id, m.user_id, m.role, m.created_at,
                    u.email, u.display_name, u.avatar_url, u.color_index
             FROM doc_members m
             JOIN users u ON u.id = m.user_id
             WHERE m.doc_id = ?1 AND m.user_id = ?2",
        )
        .bind(doc_id.to_string())
        .bind(user_id.to_string())
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "fetch_single_doc_member",
            source,
        })?;
        row.map(row_to_doc_member_record).transpose()
    }

    pub async fn create_share_link(
        &self,
        input: CreateShareLinkInput,
    ) -> Result<ShareLinkRecord, ServerError> {
        if input.role == Role::Owner {
            return Err(ServerError::InvalidInput {
                code: "INVALID_ROLE",
                message: "share links cannot grant owner access".to_owned(),
            });
        }
        let doc = self
            .get_doc_by_id(input.doc_id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(input.doc_id.to_string()))?;
        if doc.trashed_at.is_some() {
            return Err(ServerError::DocTrashed(input.doc_id.to_string()));
        }
        let id = Uuid::now_v7();
        let now = now_rfc3339_utc();
        let expires_str = input.expires_at.map(format_rfc3339_utc);

        let res = sqlx::query(
            "INSERT INTO share_links
                (id, doc_id, label, token_hash, role, require_login, password_hash, expires_at, max_uses, use_count, created_by, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11
             WHERE EXISTS (SELECT 1 FROM docs d WHERE d.id = ?2 AND d.trashed_at IS NULL)",
        )
        .bind(id.to_string())
        .bind(input.doc_id.to_string())
        .bind(&input.label)
        .bind(&input.token_hash)
        .bind(role_to_db_str(input.role))
        .bind(i64::from(input.require_login))
        .bind(&input.password_hash)
        .bind(&expires_str)
        .bind(input.max_uses.map(i64::from))
        .bind(input.created_by.to_string())
        .bind(&now)
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "create_share_link",
            source,
        })?;
        if res.rows_affected() == 0 {
            return Err(match self.get_doc_by_id(input.doc_id).await? {
                Some(d) if d.trashed_at.is_some() => {
                    ServerError::DocTrashed(input.doc_id.to_string())
                }
                None => ServerError::DocNotFound(input.doc_id.to_string()),
                Some(_) => ServerError::DocTrashed(input.doc_id.to_string()),
            });
        }

        Ok(ShareLinkRecord {
            id,
            doc_id: input.doc_id,
            label: input.label,
            role: input.role,
            require_login: input.require_login,
            has_password: input.password_hash.is_some(),
            expires_at: expires_str,
            max_uses: input.max_uses,
            use_count: 0,
            created_by: input.created_by,
            created_at: now,
            revoked_at: None,
        })
    }

    pub async fn list_share_links(
        &self,
        doc_id: Uuid,
    ) -> Result<Vec<ShareLinkRecord>, ServerError> {
        let rows = sqlx::query(
            "SELECT id, doc_id, label, role, require_login, password_hash, expires_at,
                    max_uses, use_count, created_by, created_at, revoked_at
             FROM share_links
             WHERE doc_id = ?1
             ORDER BY created_at DESC",
        )
        .bind(doc_id.to_string())
        .fetch_all(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "list_share_links",
            source,
        })?;

        rows.into_iter().map(row_to_share_link_record).collect()
    }

    pub async fn lookup_share_link_by_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<ShareLinkLookup>, ServerError> {
        let row = sqlx::query(
            "SELECT l.id, l.doc_id, d.slug AS doc_slug, d.trashed_at AS doc_trashed_at,
                    l.label, l.role, l.require_login, l.password_hash, l.expires_at,
                    l.max_uses, l.use_count, l.revoked_at
             FROM share_links l
             JOIN docs d ON d.id = l.doc_id
             WHERE l.token_hash = ?1",
        )
        .bind(token_hash)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_share_link_by_hash",
            source,
        })?;

        row.map(row_to_share_link_lookup).transpose()
    }

    pub async fn lookup_share_link_by_id(
        &self,
        link_id: Uuid,
    ) -> Result<Option<ShareLinkLookup>, ServerError> {
        let row = sqlx::query(
            "SELECT l.id, l.doc_id, d.slug AS doc_slug, d.trashed_at AS doc_trashed_at,
                    l.label, l.role, l.require_login, l.password_hash, l.expires_at,
                    l.max_uses, l.use_count, l.revoked_at
             FROM share_links l
             JOIN docs d ON d.id = l.doc_id
             WHERE l.id = ?1",
        )
        .bind(link_id.to_string())
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_share_link_by_id",
            source,
        })?;

        row.map(row_to_share_link_lookup).transpose()
    }

    pub async fn redeem_share_link_and_mint_grant(
        &self,
        link_id: Uuid,
        grant_token_hash: &[u8],
        anon_id: &str,
        default_ttl_days: u64,
    ) -> Result<Option<(ShareLinkLookup, OffsetDateTime)>, ServerError> {
        let now_dt = OffsetDateTime::now_utc();
        let now = format_rfc3339_utc(now_dt);
        let link_id_str = link_id.to_string();

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "redeem_share_link_and_mint_grant begin",
                source,
            })?;

        let res = sqlx::query(
            "UPDATE share_links
             SET use_count = use_count + 1
             WHERE id = ?1
               AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > ?2)
               AND (max_uses IS NULL OR use_count < max_uses)
               AND EXISTS (
                   SELECT 1 FROM docs d WHERE d.id = share_links.doc_id AND d.trashed_at IS NULL
               )",
        )
        .bind(&link_id_str)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "redeem_share_link_and_mint_grant update",
            source,
        })?;

        if res.rows_affected() == 0 {
            return Ok(None);
        }

        let row = sqlx::query(
            "SELECT l.id, l.doc_id, d.slug AS doc_slug, d.trashed_at AS doc_trashed_at,
                    l.label, l.role, l.require_login, l.password_hash, l.expires_at,
                    l.max_uses, l.use_count, l.revoked_at
             FROM share_links l
             JOIN docs d ON d.id = l.doc_id
             WHERE l.id = ?1",
        )
        .bind(&link_id_str)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "redeem_share_link_and_mint_grant lookup",
            source,
        })?;

        let Some(redeemed) = row.map(row_to_share_link_lookup).transpose()? else {
            return Ok(None);
        };

        let grant_expires_at = redeemed
            .expires_at
            .unwrap_or_else(|| now_dt + TimeDuration::days(default_ttl_days as i64));
        let grant_expires_str = format_rfc3339_utc(grant_expires_at);

        sqlx::query(
            "INSERT INTO share_link_grants (token_hash, share_link_id, doc_id, anon_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(grant_token_hash)
        .bind(redeemed.id.to_string())
        .bind(redeemed.doc_id.to_string())
        .bind(anon_id)
        .bind(&now)
        .bind(&grant_expires_str)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "redeem_share_link_and_mint_grant insert grant",
            source,
        })?;

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "redeem_share_link_and_mint_grant commit",
            source,
        })?;

        Ok(Some((redeemed, grant_expires_at)))
    }

    pub async fn revoke_share_link(
        &self,
        doc_id: Uuid,
        link_id: Uuid,
    ) -> Result<bool, ServerError> {
        let now = now_rfc3339_utc();
        let res = sqlx::query(
            "UPDATE share_links
             SET revoked_at = COALESCE(revoked_at, ?1)
             WHERE id = ?2 AND doc_id = ?3
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = share_links.doc_id AND d.trashed_at IS NULL)",
        )
        .bind(&now)
        .bind(link_id.to_string())
        .bind(doc_id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "revoke_share_link",
            source,
        })?;
        if res.rows_affected() == 0 {
            if let Some(d) = self.get_doc_by_id(doc_id).await? {
                if d.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(doc_id.to_string()));
                }
            }
        }
        Ok(res.rows_affected() > 0)
    }

    pub async fn lookup_share_link_grant_by_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<ShareLinkGrantLookup>, ServerError> {
        let row = sqlx::query(
            "SELECT g.share_link_id, g.doc_id, g.anon_id, g.expires_at AS grant_expires_at,
                    d.trashed_at AS doc_trashed_at,
                    l.label, l.role, l.require_login, l.expires_at AS link_expires_at, l.revoked_at
             FROM share_link_grants g
             JOIN share_links l ON l.id = g.share_link_id
             JOIN docs d ON d.id = g.doc_id
             WHERE g.token_hash = ?1",
        )
        .bind(token_hash)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_share_link_grant_by_hash",
            source,
        })?;

        row.map(row_to_share_link_grant_lookup).transpose()
    }

    // ---- Audit Logs ----

    pub async fn insert_audit_log(&self, entry: NewAuditLog) -> Result<i64, ServerError> {
        Self::insert_audit_log_with(&self.write_pool, entry).await
    }

    async fn insert_audit_log_with<'e>(
        executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
        entry: NewAuditLog,
    ) -> Result<i64, ServerError> {
        let now = now_rfc3339_utc();
        let meta_str = serde_json::to_string(&entry.metadata).unwrap_or_else(|_| "{}".to_owned());
        let res = sqlx::query(
            "INSERT INTO audit_logs
                (occurred_at, actor_user_id, actor_link_id, actor_anon_id, ip_addr, user_agent, doc_id, action, metadata, actor_token_id, actor_agent_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                     (SELECT t.name || ' · via ' || u.display_name FROM api_tokens t JOIN users u ON u.id = t.user_id WHERE t.id = ?10))",
        )
        .bind(&now)
        .bind(entry.actor_user_id.map(|u| u.to_string()))
        .bind(entry.actor_link_id.map(|u| u.to_string()))
        .bind(entry.actor_anon_id.as_deref())
        .bind(entry.ip_addr.as_deref())
        .bind(entry.user_agent.as_deref())
        .bind(entry.doc_id.map(|u| u.to_string()))
        .bind(&entry.action)
        .bind(&meta_str)
        .bind(entry.actor_token_id.map(|id| id.to_string()))
        .execute(executor)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "insert_audit_log",
            source,
        })?;
        Ok(res.last_insert_rowid())
    }

    pub async fn list_audit_logs(
        &self,
        query: &AuditLogQuery,
    ) -> Result<AuditLogPage, ServerError> {
        let limit = clamp_audit_limit(query.limit);
        let offset = i64::from(query.offset);
        let doc_id_str = query.doc_id.map(|u| u.to_string());
        let action_filter = query
            .action
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut count_qb: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new("SELECT COUNT(*) FROM audit_logs a WHERE 1=1 ");
        if let Some(did) = doc_id_str.as_deref() {
            count_qb.push(" AND a.doc_id = ");
            count_qb.push_bind(did);
        }
        if let Some(id) = query.actor_user_id {
            count_qb
                .push(" AND a.actor_user_id = ")
                .push_bind(id.to_string());
        }
        if let Some(act) = action_filter {
            count_qb.push(" AND a.action = ");
            count_qb.push_bind(act);
        }
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_audit_logs count",
                source,
            })?;

        let mut list_qb: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
            "SELECT a.id, a.occurred_at, a.actor_user_id, CAST(a.actor_token_id AS TEXT) AS actor_token_id, u.email AS actor_email,
                    COALESCE(a.actor_agent_name, u.display_name) AS actor_display_name, a.actor_link_id, a.actor_anon_id,
                    a.ip_addr, a.user_agent, a.doc_id, a.action, a.metadata
             FROM audit_logs a
             LEFT JOIN users u ON u.id = a.actor_user_id
             WHERE 1=1 ",
        );
        if let Some(did) = doc_id_str.as_deref() {
            list_qb.push(" AND a.doc_id = ");
            list_qb.push_bind(did);
        }
        if let Some(id) = query.actor_user_id {
            list_qb
                .push(" AND a.actor_user_id = ")
                .push_bind(id.to_string());
        }
        if let Some(act) = action_filter {
            list_qb.push(" AND a.action = ");
            list_qb.push_bind(act);
        }
        list_qb.push(" ORDER BY a.occurred_at DESC, a.id DESC LIMIT ");
        list_qb.push_bind(limit);
        list_qb.push(" OFFSET ");
        list_qb.push_bind(offset);

        let rows = list_qb
            .build()
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_audit_logs select",
                source,
            })?;

        let items = rows
            .into_iter()
            .map(row_to_audit_log_entry)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(AuditLogPage { items, total })
    }

    // ---- CRDT Room State ----

    pub async fn load_room_state(&self, doc_id: Uuid) -> Result<LoadedRoomState, ServerError> {
        let id_str = doc_id.to_string();
        let meta = sqlx::query(
            "SELECT d.restore_epoch,
                    d.review_status,
                    d.trashed_at,
                    s.snapshot_epoch,
                    s.last_seq,
                    s.snapshot_blob,
                    (SELECT authors_summary FROM doc_versions WHERE doc_id = d.id
                     ORDER BY version_num DESC LIMIT 1) AS version_authors,
                    EXISTS (
                        SELECT 1
                        FROM doc_updates u
                        WHERE u.doc_id = d.id AND u.seq > COALESCE(s.last_seq, 0)
                    ) AS has_tail
             FROM docs d
             LEFT JOIN doc_snapshots s ON s.doc_id = d.id
             WHERE d.id = ?1",
        )
        .bind(&id_str)
        .fetch_optional(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "load_room_state snapshot",
            source,
        })?
        .ok_or_else(|| ServerError::DocNotFound(id_str.clone()))?;

        let trashed_at: Option<String> =
            meta.try_get("trashed_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "load_room_state trashed_at",
                    source,
                })?;
        if trashed_at.is_some() {
            return Err(ServerError::DocTrashed(id_str));
        }

        let restore_epoch: i64 =
            meta.try_get("restore_epoch")
                .map_err(|source| ServerError::DbQuery {
                    context: "load_room_state restore_epoch",
                    source,
                })?;
        let snapshot_epoch: i64 = meta
            .try_get::<Option<i64>, _>("snapshot_epoch")
            .map_err(|source| ServerError::DbQuery {
                context: "load_room_state snapshot_epoch",
                source,
            })?
            .unwrap_or(0);
        let last_seq: i64 = meta
            .try_get::<Option<i64>, _>("last_seq")
            .map_err(|source| ServerError::DbQuery {
                context: "load_room_state last_seq",
                source,
            })?
            .unwrap_or(0);
        let snapshot_blob: Vec<u8> = meta
            .try_get::<Option<Vec<u8>>, _>("snapshot_blob")
            .map_err(|source| ServerError::DbQuery {
                context: "load_room_state snapshot_blob",
                source,
            })?
            .unwrap_or_default();
        let has_tail: bool = meta
            .try_get("has_tail")
            .map_err(|source| ServerError::DbQuery {
                context: "load_room_state has_tail",
                source,
            })?;

        let mut tail_updates = Vec::new();
        if has_tail {
            let update_rows = sqlx::query(
                "SELECT du.seq, du.update_blob, du.actor_key,
                        COALESCE(du.actor_name, u.display_name, du.actor_key) AS author_name,
                        COALESCE(u.color_index, 0) AS author_color
                 FROM doc_updates du LEFT JOIN users u ON du.actor_user_id = u.id
                 WHERE du.doc_id = ?1 AND seq > ?2
                 ORDER BY seq ASC",
            )
            .bind(&id_str)
            .bind(last_seq)
            .fetch_all(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "load_room_state tail_updates",
                source,
            })?;

            tail_updates.reserve(update_rows.len());
            for row in update_rows {
                let seq: i64 = row.try_get("seq").map_err(|source| ServerError::DbQuery {
                    context: "load_room_state tail seq",
                    source,
                })?;
                let update_blob: Vec<u8> =
                    row.try_get("update_blob")
                        .map_err(|source| ServerError::DbQuery {
                            context: "load_room_state tail blob",
                            source,
                        })?;
                let actor_key: String = row
                    .try_get("actor_key")
                    .map_err(history_error("load WAL actor"))?;
                let color_index = if crate::auth::actor_token_id(&actor_key).is_some() {
                    crate::auth::token_color_index(&actor_key)
                } else {
                    row.try_get::<i16, _>("author_color")
                        .map_err(history_error("load WAL author color"))?
                } as u8;
                tail_updates.push(TailUpdate {
                    seq,
                    update_blob,
                    author: VersionAuthor {
                        actor_key,
                        name: row
                            .try_get("author_name")
                            .map_err(history_error("load WAL author name"))?,
                        color_index,
                    },
                });
            }
        }

        Ok(LoadedRoomState {
            doc_id,
            snapshot_epoch: snapshot_epoch.max(0) as u64,
            restore_epoch: restore_epoch.max(0) as u64,
            last_seq,
            snapshot_blob,
            tail_updates,
            review_status: ReviewStatus::parse(
                meta.try_get("review_status")
                    .map_err(history_error("load room review status"))?,
            )?,
            authors: meta
                .try_get::<Option<sqlx::types::Json<Vec<BlockAuthor>>>, _>("version_authors")
                .map_err(history_error("load version authors"))?
                .map(|summary| summary.0)
                .unwrap_or_default(),
        })
    }

    pub async fn append_updates(
        &self,
        doc_id: Uuid,
        snapshot_epoch: u64,
        batch: &[PendingWalUpdate],
        content_md: Option<&str>,
        open_suggestions_count: Option<i32>,
    ) -> Result<i64, ServerError> {
        let id_str = doc_id.to_string();
        let now = now_rfc3339_utc();

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "append_updates begin",
                source,
            })?;

        let max_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(v), 0) FROM (
                SELECT COALESCE(last_seq, 0) AS v FROM doc_snapshots WHERE doc_id = ?1
                UNION ALL
                SELECT COALESCE(MAX(seq), 0) AS v FROM doc_updates WHERE doc_id = ?1
             )",
        )
        .bind(&id_str)
        .fetch_one(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "append_updates max_seq",
            source,
        })?;

        let mut current_seq = max_seq;
        for upd in batch {
            current_seq += 1;
            sqlx::query(
                "INSERT INTO doc_updates
                    (doc_id, seq, snapshot_epoch, actor_user_id, actor_link_id, actor_key, update_blob, created_at, actor_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )
            .bind(&id_str)
            .bind(current_seq)
            .bind(snapshot_epoch as i64)
            .bind(upd.actor_user_id.map(|u| u.to_string()))
            .bind(upd.actor_link_id.map(|u| u.to_string()))
            .bind(&upd.actor_key)
            .bind(&upd.update_blob)
            .bind(&now)
            .bind(&upd.actor_name)
            .execute(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "append_updates insert",
                source,
            })?;
        }

        sqlx::query(
            "UPDATE docs
             SET content_md = COALESCE(?1, content_md),
                 open_suggestions_count = COALESCE(?2, open_suggestions_count),
                 updated_at = ?3
             WHERE id = ?4",
        )
        .bind(content_md)
        .bind(open_suggestions_count.map(i64::from))
        .bind(&now)
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "append_updates update docs",
            source,
        })?;
        if let Some(markdown) = content_md {
            super::links::refresh_sqlite(&mut tx, doc_id, markdown).await?;
        }

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "append_updates commit",
            source,
        })?;

        Ok(current_seq)
    }

    pub async fn compact_room_snapshot(&self, input: CompactionInput) -> Result<(), ServerError> {
        self.compact_with_version(input, None, None)
            .await
            .map(|_| ())
    }

    pub(super) async fn compact_with_version(
        &self,
        input: CompactionInput,
        version: Option<CompactionVersion>,
        cursor_doc: Option<&loro::LoroDoc>,
    ) -> Result<Option<VersionSummary>, ServerError> {
        let id_str = input.doc_id.to_string();
        let now = now_rfc3339_utc();
        let byte_size = input.snapshot_blob.len() as i64;

        let mut tx = self
            .write_pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "compact_room_snapshot begin",
                source,
            })?;

        if cursor_doc.is_some() || matches!(&version, Some(CompactionVersion::Restore { .. })) {
            Self::lock_history_doc(&mut tx, input.doc_id).await?;
        }
        if let Some(doc) = cursor_doc {
            Self::refresh_open_cursors(&mut tx, input.doc_id, doc).await?;
        }
        sqlx::query(
            "INSERT INTO doc_snapshots
                (doc_id, snapshot_epoch, last_seq, version_vector, frontiers, shallow_since_frontiers, snapshot_blob, byte_size, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (doc_id) DO UPDATE SET
                snapshot_epoch = excluded.snapshot_epoch,
                last_seq = excluded.last_seq,
                version_vector = excluded.version_vector,
                frontiers = excluded.frontiers,
                shallow_since_frontiers = excluded.shallow_since_frontiers,
                snapshot_blob = excluded.snapshot_blob,
                byte_size = excluded.byte_size,
                updated_at = excluded.updated_at",
        )
        .bind(&id_str)
        .bind(input.snapshot_epoch as i64)
        .bind(input.last_seq)
        .bind(&input.version_vector)
        .bind(&input.frontiers)
        .bind(&input.shallow_since_frontiers)
        .bind(&input.snapshot_blob)
        .bind(byte_size)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot upsert",
            source,
        })?;

        sqlx::query("DELETE FROM doc_updates WHERE doc_id = ?1 AND seq <= ?2")
            .bind(&id_str)
            .bind(input.last_seq)
            .execute(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "compact_room_snapshot prune doc_updates",
                source,
            })?;

        sqlx::query(
            "UPDATE docs
             SET content_md = COALESCE(?1, content_md),
                 open_suggestions_count = COALESCE(?2, open_suggestions_count),
                 updated_at = ?3
             WHERE id = ?4",
        )
        .bind(input.content_md.as_deref())
        .bind(input.open_suggestions_count.map(i64::from))
        .bind(&now)
        .bind(&id_str)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot update docs",
            source,
        })?;
        if let Some(markdown) = input.content_md.as_deref() {
            super::links::refresh_sqlite(&mut tx, input.doc_id, markdown).await?;
        }

        let created = match version {
            Some(CompactionVersion::Auto(version)) => {
                // The docs UPDATE holds the same writer lock as version creation.
                let recent = self.demo_history_limits && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM doc_versions WHERE doc_id = $1 AND kind = 'auto' AND created_at > strftime('%Y-%m-%dT%H:%M:%fZ','now','-10 minutes'))"
                ).bind(input.doc_id.to_string()).fetch_one(&mut *tx).await.map_err(history_error("check automatic version interval"))?;
                if recent {
                    None
                } else {
                    Self::insert_version(&mut tx, input.doc_id, version, true).await?
                }
            }
            Some(CompactionVersion::Restore { version, audit }) => {
                sqlx::query("UPDATE docs SET restore_epoch = restore_epoch + 1 WHERE id = ?1")
                    .bind(&id_str)
                    .execute(&mut *tx)
                    .await
                    .map_err(history_error("advance restore epoch"))?;
                let created = Self::insert_version(&mut tx, input.doc_id, version, false)
                    .await?
                    .ok_or_else(|| {
                        ServerError::Storage("restore version insert returned no row".into())
                    })?;
                Self::insert_audit_log_with(&mut *tx, audit).await?;
                Some(created)
            }
            None => None,
        };
        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot commit",
            source,
        })?;

        Ok(created)
    }

    pub async fn count_doc_updates(&self, doc_id: Uuid) -> Result<i64, ServerError> {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM doc_updates WHERE doc_id = ?1")
            .bind(doc_id.to_string())
            .fetch_one(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "count_doc_updates",
                source,
            })
    }

    pub async fn get_doc_content_md(&self, doc_id: Uuid) -> Result<Option<String>, ServerError> {
        sqlx::query_scalar::<_, String>("SELECT content_md FROM docs WHERE id = ?1")
            .bind(doc_id.to_string())
            .fetch_optional(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "get_doc_content_md",
                source,
            })
    }
}

fn lock_path_for(db: &Path) -> PathBuf {
    let resolved = fs::canonicalize(db)
        .ok()
        .or_else(|| {
            let parent = db.parent().filter(|p| !p.as_os_str().is_empty());
            Some(
                fs::canonicalize(parent.unwrap_or(Path::new(".")))
                    .ok()?
                    .join(db.file_name()?),
            )
        })
        .unwrap_or_else(|| db.to_path_buf());
    let mut path = resolved.into_os_string();
    path.push(".paraph.lock");
    PathBuf::from(path)
}

fn decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_memory_sqlite(url: &str) -> bool {
    let body = url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    let (database, params) = body.split_once('?').unwrap_or((body, ""));
    if database == ":memory:" || database == "file::memory:" {
        return true;
    }
    params.split('&').any(|pair| {
        pair.split_once('=').is_some_and(|(key, value)| {
            decode_query_component(key) == "mode" && decode_query_component(value) == "memory"
        })
    })
}

fn append_sqlite_filters<'a>(
    qb: &mut QueryBuilder<'a, Sqlite>,
    query: &DocListQuery,
    tag: Option<&'a str>,
    fts_expr: Option<&'a str>,
    trash_q: Option<&'a str>,
    user_id: Option<&'a str>,
) {
    if query.status == DocStatusFilter::Trash {
        qb.push(" WHERE d.trashed_at IS NOT NULL ");
    } else {
        qb.push(" WHERE d.trashed_at IS NULL ");
    }

    if let Some(uid) = user_id {
        qb.push(" AND (d.owner_id = ");
        qb.push_bind(uid);
        qb.push(" OR EXISTS (SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = ");
        qb.push_bind(uid);
        qb.push(") OR EXISTS (SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id=g.team_id WHERE g.doc_id=d.id AND tm.user_id=");
        qb.push_bind(uid);
        qb.push(")) ");
    }

    if query.personal {
        qb.push(" AND d.team_id IS NULL ");
    }
    if let Some(id) = query.token_doc_id {
        qb.push(" AND d.id=").push_bind(id.to_string());
    }
    for team_id in [query.team_id, query.token_team_id].into_iter().flatten() {
        qb.push(" AND (d.team_id = ")
            .push_bind(team_id.to_string())
            .push(" OR EXISTS (SELECT 1 FROM doc_team_grants g WHERE g.doc_id=d.id AND g.team_id=")
            .push_bind(team_id.to_string())
            .push(")) ");
    }

    if let Some(review_status) = query.status.review_status_filter() {
        qb.push(" AND d.review_status = ");
        qb.push_bind(review_status);
    }

    match query.folder {
        FolderFilter::Any => {}
        FolderFilter::Unfiled => {
            qb.push(" AND d.folder_id IS NULL ");
        }
        FolderFilter::In(folder) => {
            qb.push(" AND d.folder_id = ").push_bind(folder.to_string());
        }
        FolderFilter::Within(folder) => {
            qb.push(" AND d.folder_id IN (WITH RECURSIVE sub(id, depth) AS (SELECT ")
                .push_bind(folder.to_string())
                .push(", 1 UNION ALL SELECT f.id, sub.depth + 1 FROM folders f JOIN sub ON f.parent_id = sub.id WHERE sub.depth < 64) SELECT id FROM sub) ");
        }
    }

    if let Some(tag_val) = tag {
        qb.push(" AND EXISTS (SELECT 1 FROM json_each(d.tags) WHERE value = ");
        qb.push_bind(tag_val);
        qb.push(") ");
    }

    if let Some(expr) = fts_expr {
        qb.push(" AND docs_fts MATCH ");
        qb.push_bind(expr);
    }

    if let Some(raw_q) = trash_q {
        qb.push(" AND (instr(lower(d.title), lower(");
        qb.push_bind(raw_q);
        qb.push(")) > 0 OR instr(lower(d.content_md), lower(");
        qb.push_bind(raw_q);
        qb.push(")) > 0) ");
    }
}

fn parse_uuid_str(raw: &str, context: &'static str) -> Result<Uuid, ServerError> {
    Uuid::parse_str(raw).map_err(|err| ServerError::DbQuery {
        context,
        source: sqlx::Error::Decode(Box::new(err)),
    })
}

fn row_to_user_record(row: SqliteRow) -> Result<UserRecord, ServerError> {
    let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
        context: "decode user id",
        source,
    })?;
    let color_index: i64 = row
        .try_get("color_index")
        .map_err(|source| ServerError::DbQuery {
            context: "decode user color_index",
            source,
        })?;
    let is_admin: i64 =
        row.try_get("is_instance_admin")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user is_instance_admin",
                source,
            })?;
    Ok(UserRecord {
        id: parse_uuid_str(&id_str, "decode user id uuid")?,
        email: row
            .try_get("email")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user email",
                source,
            })?,
        display_name: row
            .try_get("display_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user display_name",
                source,
            })?,
        avatar_url: row
            .try_get("avatar_url")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user avatar_url",
                source,
            })?,
        color_index: color_index as i16,
        is_instance_admin: is_admin != 0,
        oidc_issuer: row
            .try_get("oidc_issuer")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user oidc_issuer",
                source,
            })?,
        oidc_subject: row
            .try_get("oidc_subject")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user oidc_subject",
                source,
            })?,
    })
}

fn row_to_doc_record(row: SqliteRow) -> Result<DocRecord, ServerError> {
    let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
        context: "decode doc id",
        source,
    })?;
    let owner_id_str: String = row
        .try_get("owner_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode doc owner_id",
            source,
        })?;
    let tags_raw: String = row.try_get("tags").map_err(|source| ServerError::DbQuery {
        context: "decode doc tags",
        source,
    })?;
    let tags: Vec<String> =
        serde_json::from_str(&tags_raw).map_err(|err| ServerError::DbQuery {
            context: "decode doc tags json",
            source: sqlx::Error::Decode(Box::new(err)),
        })?;
    let content_md: String = row
        .try_get("content_md")
        .map_err(|source| ServerError::DbQuery {
            context: "decode doc content_md",
            source,
        })?;
    let open_suggestions_count: i64 =
        row.try_get("open_suggestions_count")
            .map_err(|source| ServerError::DbQuery {
                context: "decode open_suggestions_count",
                source,
            })?;
    let open_comments_count: i64 =
        row.try_get("open_comments_count")
            .map_err(|source| ServerError::DbQuery {
                context: "decode open_comments_count",
                source,
            })?;
    let owner_color_index: i64 =
        row.try_get("owner_color_index")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_color_index",
                source,
            })?;

    Ok(DocRecord {
        id: parse_uuid_str(&id_str, "decode doc id uuid")?,
        slug: row.try_get("slug").map_err(|source| ServerError::DbQuery {
            context: "decode slug",
            source,
        })?,
        title: row
            .try_get("title")
            .map_err(|source| ServerError::DbQuery {
                context: "decode title",
                source,
            })?,
        tags,
        review_status: row
            .try_get("review_status")
            .map_err(|source| ServerError::DbQuery {
                context: "decode review_status",
                source,
            })?,
        restore_epoch: row
            .try_get("restore_epoch")
            .map_err(|source| ServerError::DbQuery {
                context: "decode restore_epoch",
                source,
            })?,
        open_suggestions_count: open_suggestions_count as i32,
        open_comments_count: open_comments_count as i32,
        excerpt: make_excerpt(&content_md),
        owner_id: parse_uuid_str(&owner_id_str, "decode owner_id uuid")?,
        owner_name: row
            .try_get("owner_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_name",
                source,
            })?,
        team_slug: row.try_get("team_slug").map_err(super::team_db_error)?,
        team_name: row.try_get("team_name").map_err(super::team_db_error)?,
        team_id: row
            .try_get::<Option<String>, _>("team_id")
            .map_err(super::team_db_error)?
            .map(|s| parse_uuid_str(&s, "team id"))
            .transpose()?,
        owner_color_index: owner_color_index as i16,
        effective_role: row
            .try_get::<Option<String>, _>("effective_role")
            .ok()
            .flatten()
            .as_deref()
            .map(parse_db_role)
            .transpose()?,
        created_at: row
            .try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode created_at",
                source,
            })?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode updated_at",
                source,
            })?,
        trashed_at: row
            .try_get("trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode trashed_at",
                source,
            })?,
        folder_id: row
            .try_get::<Option<String>, _>("folder_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode folder_id",
                source,
            })?
            .map(|s| parse_uuid_str(&s, "folder id"))
            .transpose()?,
    })
}

fn row_to_doc_member_record(row: SqliteRow) -> Result<DocMemberRecord, ServerError> {
    let doc_id_str: String = row
        .try_get("doc_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode member doc_id",
            source,
        })?;
    let user_id_str: String = row
        .try_get("user_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode member user_id",
            source,
        })?;
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode member role",
        source,
    })?;
    let color_index: i64 = row
        .try_get("color_index")
        .map_err(|source| ServerError::DbQuery {
            context: "decode member color_index",
            source,
        })?;
    Ok(DocMemberRecord {
        doc_id: parse_uuid_str(&doc_id_str, "decode member doc_id uuid")?,
        user_id: parse_uuid_str(&user_id_str, "decode member user_id uuid")?,
        email: row
            .try_get("email")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member email",
                source,
            })?,
        display_name: row
            .try_get("display_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member display_name",
                source,
            })?,
        avatar_url: row
            .try_get("avatar_url")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member avatar_url",
                source,
            })?,
        color_index: color_index as i16,
        role: parse_db_role(&role_raw)?,
        is_owner: false,
        created_at: row
            .try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member created_at",
                source,
            })?,
    })
}

fn row_to_share_link_record(row: SqliteRow) -> Result<ShareLinkRecord, ServerError> {
    let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
        context: "decode share_link id",
        source,
    })?;
    let doc_id_str: String = row
        .try_get("doc_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode share_link doc_id",
            source,
        })?;
    let created_by_str: String =
        row.try_get("created_by")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link created_by",
                source,
            })?;
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode share_link role",
        source,
    })?;
    let req_login: i64 = row
        .try_get("require_login")
        .map_err(|source| ServerError::DbQuery {
            context: "decode share_link require_login",
            source,
        })?;
    let password_hash: Option<String> =
        row.try_get("password_hash")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link password_hash",
                source,
            })?;
    let max_uses: Option<i64> = row
        .try_get("max_uses")
        .map_err(|source| ServerError::DbQuery {
            context: "decode share_link max_uses",
            source,
        })?;
    let use_count: i64 = row
        .try_get("use_count")
        .map_err(|source| ServerError::DbQuery {
            context: "decode share_link use_count",
            source,
        })?;
    Ok(ShareLinkRecord {
        id: parse_uuid_str(&id_str, "decode share_link id uuid")?,
        doc_id: parse_uuid_str(&doc_id_str, "decode share_link doc_id uuid")?,
        label: row
            .try_get("label")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link label",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        require_login: req_login != 0,
        has_password: password_hash.is_some(),
        expires_at: row
            .try_get("expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link expires_at",
                source,
            })?,
        max_uses: max_uses.map(|v| v as i32),
        use_count: use_count as i32,
        created_by: parse_uuid_str(&created_by_str, "decode share_link created_by uuid")?,
        created_at: row
            .try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link created_at",
                source,
            })?,
        revoked_at: row
            .try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link revoked_at",
                source,
            })?,
    })
}

fn row_to_share_link_lookup(row: SqliteRow) -> Result<ShareLinkLookup, ServerError> {
    let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
        context: "decode lookup id",
        source,
    })?;
    let doc_id_str: String = row
        .try_get("doc_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode lookup doc_id",
            source,
        })?;
    let doc_trashed_at: Option<String> =
        row.try_get("doc_trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup doc_trashed_at",
                source,
            })?;
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode lookup role",
        source,
    })?;
    let req_login: i64 = row
        .try_get("require_login")
        .map_err(|source| ServerError::DbQuery {
            context: "decode lookup require_login",
            source,
        })?;
    let expires_raw: Option<String> =
        row.try_get("expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup expires_at",
                source,
            })?;
    let revoked_raw: Option<String> =
        row.try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup revoked_at",
                source,
            })?;
    let max_uses: Option<i64> = row
        .try_get("max_uses")
        .map_err(|source| ServerError::DbQuery {
            context: "decode lookup max_uses",
            source,
        })?;
    let use_count: i64 = row
        .try_get("use_count")
        .map_err(|source| ServerError::DbQuery {
            context: "decode lookup use_count",
            source,
        })?;

    Ok(ShareLinkLookup {
        id: parse_uuid_str(&id_str, "decode lookup id uuid")?,
        doc_id: parse_uuid_str(&doc_id_str, "decode lookup doc_id uuid")?,
        doc_slug: row
            .try_get("doc_slug")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup doc_slug",
                source,
            })?,
        doc_trashed: doc_trashed_at.is_some(),
        label: row
            .try_get("label")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup label",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        require_login: req_login != 0,
        password_hash: row
            .try_get("password_hash")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup password_hash",
                source,
            })?,
        expires_at: expires_raw.as_deref().map(parse_rfc3339_utc).transpose()?,
        max_uses: max_uses.map(|v| v as i32),
        use_count: use_count as i32,
        revoked_at: revoked_raw.as_deref().map(parse_rfc3339_utc).transpose()?,
    })
}

fn row_to_share_link_grant_lookup(row: SqliteRow) -> Result<ShareLinkGrantLookup, ServerError> {
    let share_link_id_str: String =
        row.try_get("share_link_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant share_link_id",
                source,
            })?;
    let doc_id_str: String = row
        .try_get("doc_id")
        .map_err(|source| ServerError::DbQuery {
            context: "decode grant doc_id",
            source,
        })?;
    let doc_trashed_at: Option<String> =
        row.try_get("doc_trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant doc_trashed_at",
                source,
            })?;
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode grant role",
        source,
    })?;
    let req_login: i64 = row
        .try_get("require_login")
        .map_err(|source| ServerError::DbQuery {
            context: "decode grant require_login",
            source,
        })?;
    let grant_expires_raw: Option<String> =
        row.try_get("grant_expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant expires_at",
                source,
            })?;
    let link_expires_raw: Option<String> =
        row.try_get("link_expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant link_expires_at",
                source,
            })?;
    let revoked_raw: Option<String> =
        row.try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant revoked_at",
                source,
            })?;

    Ok(ShareLinkGrantLookup {
        share_link_id: parse_uuid_str(&share_link_id_str, "decode grant share_link_id uuid")?,
        doc_id: parse_uuid_str(&doc_id_str, "decode grant doc_id uuid")?,
        doc_trashed: doc_trashed_at.is_some(),
        anon_id: row
            .try_get("anon_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant anon_id",
                source,
            })?,
        grant_expires_at: grant_expires_raw
            .as_deref()
            .map(parse_rfc3339_utc)
            .transpose()?,
        label: row
            .try_get("label")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant label",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        require_login: req_login != 0,
        link_expires_at: link_expires_raw
            .as_deref()
            .map(parse_rfc3339_utc)
            .transpose()?,
        revoked_at: revoked_raw.as_deref().map(parse_rfc3339_utc).transpose()?,
    })
}

fn row_to_audit_log_entry(row: SqliteRow) -> Result<AuditLogEntry, ServerError> {
    let actor_user_raw: Option<String> =
        row.try_get("actor_user_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_user_id",
                source,
            })?;
    let actor_link_raw: Option<String> =
        row.try_get("actor_link_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_link_id",
                source,
            })?;
    let doc_id_raw: Option<String> =
        row.try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit doc_id",
                source,
            })?;
    let meta_raw: String = row
        .try_get("metadata")
        .map_err(|source| ServerError::DbQuery {
            context: "decode audit metadata",
            source,
        })?;
    let metadata: JsonValue =
        serde_json::from_str(&meta_raw).unwrap_or_else(|_| JsonValue::Object(Default::default()));

    Ok(AuditLogEntry {
        actor_token_id: row
            .try_get::<Option<sqlx::types::Text<Uuid>>, _>("actor_token_id")
            .map_err(history_error("decode audit token id"))?
            .map(|id| id.0),
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode audit id",
            source,
        })?,
        occurred_at: row
            .try_get("occurred_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit occurred_at",
                source,
            })?,
        actor_user_id: actor_user_raw
            .as_deref()
            .map(|s| parse_uuid_str(s, "decode audit actor_user_id uuid"))
            .transpose()?,
        actor_email: row
            .try_get("actor_email")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_email",
                source,
            })?,
        actor_display_name: row.try_get("actor_display_name").map_err(|source| {
            ServerError::DbQuery {
                context: "decode audit actor_display_name",
                source,
            }
        })?,
        actor_link_id: actor_link_raw
            .as_deref()
            .map(|s| parse_uuid_str(s, "decode audit actor_link_id uuid"))
            .transpose()?,
        actor_anon_id: row
            .try_get("actor_anon_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_anon_id",
                source,
            })?,
        ip_addr: row
            .try_get("ip_addr")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit ip_addr",
                source,
            })?,
        user_agent: row
            .try_get("user_agent")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit user_agent",
                source,
            })?,
        doc_id: doc_id_raw
            .as_deref()
            .map(|s| parse_uuid_str(s, "decode audit doc_id uuid"))
            .transpose()?,
        action: row
            .try_get("action")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit action",
                source,
            })?,
        metadata,
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.is_unique_violation(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_detection_uses_parsed_options_and_query() {
        for url in [
            "sqlite::memory:",
            "sqlite://:memory:",
            "sqlite://?mode=memory&cache=shared",
            "sqlite://?mode=%6demory&cache=shared",
            "sqlite:file:memdb?mode=memory&cache=shared",
        ] {
            assert!(is_memory_sqlite(url), "{url}");
        }
        for url in [
            "sqlite:///tmp/foo-mode=memory.db?mode=rwc",
            "sqlite:///tmp/notes:memory:.db",
        ] {
            assert!(!is_memory_sqlite(url), "{url}");
        }
    }
}
