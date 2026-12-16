mod approvals;
mod attachments;
mod comments;
mod versions;

use std::str::FromStr;
use std::time::Duration;

use paraph_core::Role;
use serde_json::Value as JsonValue;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow};
use sqlx::{Postgres, QueryBuilder, Row};
use time::{Duration as TimeDuration, OffsetDateTime};
use tracing::warn;
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::links::LinkIndex as _;
use crate::store::versions::{
    history_error, BlockAuthor, CompactionVersion, VersionAuthor, VersionSummary,
};
use crate::store::{
    build_initial_doc_snapshot, build_postgres_fts_query, clamp_audit_limit, clamp_list_limit,
    clamp_search_query, clamp_user_search_limit, format_rfc3339_utc, generate_slug, make_excerpt,
    normalize_tags, parse_db_role, role_to_db_str, title_from_slug, validate_slug, validate_title,
    AuditLogEntry, AuditLogPage, AuditLogQuery, CompactionInput, CreateDocInput,
    CreateShareLinkInput, DocListPage, DocListQuery, DocMemberRecord, DocRecord, DocStatusFilter,
    FolderFilter, LoadedRoomState, NewAuditLog, PendingWalUpdate, ReviewStatus, SessionUserRecord,
    ShareLinkGrantLookup, ShareLinkLookup, ShareLinkRecord, TailUpdate, UserRecord,
    DEFAULT_OWNER_COLOR_INDEX, DEFAULT_OWNER_EMAIL, DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME,
};

static PG_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/postgres");

#[derive(Clone)]
pub struct PgStore {
    pub(crate) demo_history_limits: bool,
    pub(crate) pool: PgPool,
}

impl PgStore {
    pub async fn connect(url: &str) -> Result<Self, ServerError> {
        let pool = PgPoolOptions::new()
            .min_connections(4)
            .max_connections(16)
            .acquire_timeout(Duration::from_secs(10))
            .connect(url)
            .await
            .map_err(|e| ServerError::DbConnect {
                backend: "postgres",
                message: e.to_string(),
            })?;

        Self::migrate(&pool).await?;

        let store = Self {
            pool,
            demo_history_limits: false,
        };
        store.seed_default_owner().await?;
        Ok(store)
    }

    /// Connects without migrating or seeding. Every transaction is read-only.
    pub async fn connect_read_only(url: &str) -> Result<Self, ServerError> {
        Self::connect_existing(url, true).await
    }

    pub(super) async fn connect_existing(url: &str, read_only: bool) -> Result<Self, ServerError> {
        let connect_error = |message: String| ServerError::DbConnect {
            backend: "postgres",
            message,
        };
        let mut options =
            PgConnectOptions::from_str(url).map_err(|e| connect_error(e.to_string()))?;
        if read_only {
            options = options.options([("default_transaction_read_only", "on")]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .map_err(|e| connect_error(e.to_string()))?;
        Ok(Self {
            pool,
            demo_history_limits: false,
        })
    }

    /// Runs migrations, then indexes existing documents' links once. The index and its marker
    /// commit together, so an interrupted backfill reruns on the next start.
    async fn migrate(pool: &PgPool) -> Result<(), ServerError> {
        let query_error = |source| ServerError::DbQuery {
            context: "backfill document links",
            source,
        };
        PG_MIGRATOR
            .run(pool)
            .await
            .map_err(|source| ServerError::DbMigrate {
                backend: "postgres",
                source,
            })?;
        let mut tx = pool.begin().await.map_err(query_error)?;
        // Servers starting together take turns, so only the first one rebuilds.
        sqlx::query("LOCK TABLE backfill_markers IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(query_error)?;
        let done: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backfill_markers WHERE name = $1)")
                .bind(super::links::BACKFILL)
                .fetch_one(&mut *tx)
                .await
                .map_err(query_error)?;
        if !done {
            tx.rebuild_links().await?;
            sqlx::query("INSERT INTO backfill_markers (name, completed_at) VALUES ($1, now())")
                .bind(super::links::BACKFILL)
                .execute(&mut *tx)
                .await
                .map_err(query_error)?;
        }
        tx.commit().await.map_err(query_error)
    }

    async fn seed_default_owner(&self) -> Result<(), ServerError> {
        sqlx::query(
            "INSERT INTO users (id, email, display_name, color_index, is_instance_admin)
             VALUES ($1, $2, $3, $4, TRUE)
             ON CONFLICT DO NOTHING",
        )
        .bind(DEFAULT_OWNER_ID)
        .bind(DEFAULT_OWNER_EMAIL)
        .bind(DEFAULT_OWNER_NAME)
        .bind(DEFAULT_OWNER_COLOR_INDEX)
        .execute(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "seed_default_owner",
            source,
        })?;
        Ok(())
    }

    pub async fn ping(&self) -> Result<(), ServerError> {
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&self.pool)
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
        let now = OffsetDateTime::now_utc();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_oidc_user begin",
                source,
            })?;

        let existing_by_oidc: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM users WHERE oidc_issuer = $1 AND oidc_subject = $2")
                .bind(issuer)
                .bind(subject)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|source| ServerError::DbQuery {
                    context: "upsert_oidc_user lookup oidc",
                    source,
                })?;

        let uid = if let Some(id) = existing_by_oidc {
            let upd = sqlx::query(
                "UPDATE users
                 SET email = $1, display_name = $2, avatar_url = $3, last_seen_at = $4
                 WHERE id = $5",
            )
            .bind(&email_norm)
            .bind(display_name)
            .bind(avatar_url)
            .bind(now)
            .bind(id)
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
            id
        } else {
            let existing_by_email = sqlx::query(
                "SELECT id, oidc_issuer, oidc_subject, is_instance_admin, password_hash
                 FROM users
                 WHERE lower(email) = lower($1)",
            )
            .bind(&email_norm)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_oidc_user lookup email",
                source,
            })?;

            if let Some(row) = existing_by_email {
                let id: Uuid = row.try_get("id").map_err(|source| ServerError::DbQuery {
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
                let is_admin: bool =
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
                    || is_admin
                    || password_hash.is_some()
                {
                    return Err(ServerError::Forbidden {
                        code: "OIDC_EMAIL_CONFLICT",
                        message: "an account with this email already exists with a different authentication method".to_owned(),
                    });
                }

                let linked = sqlx::query(
                    "UPDATE users
                     SET oidc_issuer = $1,
                         oidc_subject = $2,
                         display_name = $3,
                         avatar_url = COALESCE($4, avatar_url),
                         last_seen_at = $5
                     WHERE id = $6
                       AND oidc_issuer IS NULL
                       AND oidc_subject IS NULL
                       AND is_instance_admin = FALSE
                       AND password_hash IS NULL",
                )
                .bind(issuer)
                .bind(subject)
                .bind(display_name)
                .bind(avatar_url)
                .bind(now)
                .bind(id)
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
                id
            } else {
                let id = Uuid::now_v7();
                let ins = sqlx::query(
                    "INSERT INTO users
                        (id, oidc_issuer, oidc_subject, email, display_name, avatar_url, color_index, is_instance_admin, created_at, last_seen_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, FALSE, $8, $8)",
                )
                .bind(id)
                .bind(issuer)
                .bind(subject)
                .bind(&email_norm)
                .bind(display_name)
                .bind(avatar_url)
                .bind(color_index.rem_euclid(8))
                .bind(now)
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
                id
            }
        };

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "upsert_oidc_user commit",
            source,
        })?;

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
        let now = OffsetDateTime::now_utc();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "upsert_local_admin begin",
                source,
            })?;

        let existing = sqlx::query(
            "SELECT id, oidc_issuer, oidc_subject
             FROM users
             WHERE lower(email) = lower($1)",
        )
        .bind(&email_norm)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "upsert_local_admin lookup",
            source,
        })?;

        let uid = if let Some(row) = existing {
            let id: Uuid = row.try_get("id").map_err(|source| ServerError::DbQuery {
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
                 SET password_hash = $1, is_instance_admin = TRUE
                 WHERE id = $2
                   AND oidc_issuer IS NULL
                   AND oidc_subject IS NULL",
            )
            .bind(password_hash)
            .bind(id)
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
            id
        } else {
            let id = Uuid::now_v7();
            let ins = sqlx::query(
                "INSERT INTO users
                    (id, email, display_name, color_index, is_instance_admin, password_hash, created_at)
                 VALUES ($1, $2, $3, $4, TRUE, $5, $6)",
            )
            .bind(id)
            .bind(&email_norm)
            .bind(display_name)
            .bind(color_index.rem_euclid(8))
            .bind(password_hash)
            .bind(now)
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
            id
        };

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "upsert_local_admin commit",
            source,
        })?;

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
             WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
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
             WHERE lower(email) = lower($1)",
        )
        .bind(&email_norm)
        .fetch_optional(&self.pool)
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
                 WHERE id != $1
                 ORDER BY display_name ASC, email ASC
                 LIMIT $2",
            )
            .bind(DEFAULT_OWNER_ID)
            .bind(capped_limit)
            .fetch_all(&self.pool)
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
                 WHERE id != $1
                   AND (strpos(lower(email), lower($2)) > 0 OR strpos(lower(display_name), lower($2)) > 0)
                 ORDER BY display_name ASC, email ASC
                 LIMIT $3",
            )
            .bind(DEFAULT_OWNER_ID)
            .bind(&needle)
            .bind(capped_limit)
            .fetch_all(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, ip_addr, user_agent, created_at, last_active_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $5, $6)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(ip_addr)
        .bind(user_agent)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        let row = sqlx::query(
            "SELECT u.id, u.email, u.display_name, u.avatar_url, u.color_index, u.is_instance_admin,
                    u.oidc_issuer, u.oidc_subject, s.last_active_at, s.expires_at
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = $1
               AND s.revoked_at IS NULL
               AND s.expires_at > $2",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "get_session_user",
            source,
        })?;

        let Some(r) = row else {
            return Ok(None);
        };
        let last_active: OffsetDateTime =
            r.try_get("last_active_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "get_session_user last_active_at",
                    source,
                })?;
        let mut session_expires_at: OffsetDateTime =
            r.try_get("expires_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "get_session_user expires_at",
                    source,
                })?;
        let user = row_to_user_record(r)?;

        let mut slid = false;
        if now - last_active >= TimeDuration::minutes(5) {
            let new_exp = now + TimeDuration::days(sliding_ttl_days as i64);
            match sqlx::query(
                "UPDATE sessions SET last_active_at = $1, expires_at = $2 WHERE token_hash = $3 AND revoked_at IS NULL",
            )
            .bind(now)
            .bind(new_exp)
            .bind(token_hash)
            .execute(&self.pool)
            .await
            {
                Ok(res) => {
                    if res.rows_affected() > 0 {
                        slid = true;
                        session_expires_at = new_exp;
                    }
                }
                Err(err) => {
                    warn!(user_id = %user.id, error = %err, "failed to slide Postgres session expiry");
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
        let now = OffsetDateTime::now_utc();
        let row = sqlx::query(
            "SELECT u.id, u.email, u.display_name, u.avatar_url, u.color_index, u.is_instance_admin,
                    u.oidc_issuer, u.oidc_subject, s.expires_at
             FROM sessions s
             JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = $1
               AND s.revoked_at IS NULL
               AND s.expires_at > $2",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_active_session",
            source,
        })?;

        let Some(r) = row else {
            return Ok(None);
        };
        let expires_at: OffsetDateTime =
            r.try_get("expires_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "lookup_active_session expires_at",
                    source,
                })?;
        let user = row_to_user_record(r)?;
        Ok(Some((user, expires_at)))
    }

    pub async fn revoke_session(&self, token_hash: &[u8]) -> Result<bool, ServerError> {
        let now = OffsetDateTime::now_utc();
        let res = sqlx::query(
            "UPDATE sessions SET revoked_at = $1 WHERE token_hash = $2 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(token_hash)
        .execute(&self.pool)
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

        let now = OffsetDateTime::now_utc();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "create_doc begin",
                source,
            })?;

        if let Some(team_id) = input.team_id {
            let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM teams t JOIN users u ON u.id=$2 WHERE t.id=$1 AND (u.is_instance_admin OR EXISTS(SELECT 1 FROM team_members m WHERE m.team_id=t.id AND m.user_id=u.id)))")
                .bind(team_id).bind(owner_id).fetch_one(&mut *tx).await.map_err(super::team_db_error)?;
            if !allowed {
                return Err(ServerError::Forbidden {
                    code: "TEAM_MEMBERSHIP_REQUIRED",
                    message: "team membership is required".into(),
                });
            }
        }

        let insert_res = sqlx::query(
            "INSERT INTO docs (id, slug, title, owner_id, tags, content_md, created_at, updated_at, team_id, folder_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8, $9)",
        )
        .bind(id)
        .bind(&slug)
        .bind(&title)
        .bind(owner_id)
        .bind(&tags)
        .bind(&initial.content_md)
        .bind(now)
        .bind(input.team_id)
        .bind(input.folder_id)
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
                .bind(id).bind(team_id).bind(owner_id).execute(&mut *tx).await.map_err(super::team_db_error)?;
        }

        sqlx::query(
            "INSERT INTO doc_snapshots
                (doc_id, snapshot_epoch, last_seq, version_vector, frontiers, snapshot_blob, byte_size, updated_at)
             VALUES ($1, 0, 0, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(&initial.version_vector)
        .bind(&initial.frontiers)
        .bind(&initial.snapshot_blob)
        .bind(initial.snapshot_blob.len() as i32)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "create_doc insert doc_snapshots",
            source,
        })?;
        super::links::refresh_pg(&mut tx, id, &initial.content_md).await?;

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "create_doc commit",
            source,
        })?;

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    pub async fn get_doc_by_id(&self, id: Uuid) -> Result<Option<DocRecord>, ServerError> {
        Self::read_doc_by_id(&self.pool, id).await
    }
    async fn read_doc_by_id<'a>(
        executor: impl sqlx::Executor<'a, Database = Postgres>,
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
             WHERE d.id = $1",
        )
        .bind(id)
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
             WHERE d.slug = $1",
        )
        .bind(slug)
        .fetch_optional(&self.pool)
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
        let available_tags = self.list_available_tags(query.user_id, query).await?;
        let trimmed_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let trimmed_tag = query
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = clamp_list_limit(query.limit);
        let offset = i64::from(query.offset);

        let pg_fts_query = match trimmed_q {
            Some(raw) => match build_postgres_fts_query(raw) {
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
        };

        let mut count_qb: QueryBuilder<'_, Postgres> =
            QueryBuilder::new("SELECT COUNT(*) FROM docs d ");
        append_pg_filters(
            &mut count_qb,
            query,
            trimmed_tag,
            pg_fts_query.as_deref(),
            query.user_id,
        );
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_docs count",
                source,
            })?;

        let mut list_qb: QueryBuilder<'_, Postgres> = QueryBuilder::new(
            "SELECT d.id, d.slug, d.title, d.tags, d.review_status, d.restore_epoch,
                    d.open_suggestions_count, d.open_comments_count, d.content_md,
                    d.team_id, (SELECT slug FROM teams WHERE id=d.team_id) AS team_slug,
                    (SELECT name FROM teams WHERE id=d.team_id) AS team_name, d.owner_id, u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at, d.folder_id, ",
        );
        if query.user_id.is_some() {
            list_qb
                .push(include_str!("member_role.sql"))
                .push(" AS effective_role ");
        } else {
            list_qb.push("'owner' AS effective_role ");
        }
        list_qb.push("FROM docs d JOIN users u ON u.id = d.owner_id ");
        if let Some(uid) = query.user_id {
            list_qb.push("JOIN users viewer ON viewer.id = ");
            list_qb.push_bind(uid);
            list_qb.push(" ");
        }
        append_pg_filters(
            &mut list_qb,
            query,
            trimmed_tag,
            pg_fts_query.as_deref(),
            query.user_id,
        );
        if let Some(tsq) = pg_fts_query.as_deref() {
            list_qb.push(" ORDER BY ts_rank(d.search_tsv, to_tsquery('english', ");
            list_qb.push_bind(tsq);
            list_qb.push(")) DESC, d.updated_at DESC ");
        } else {
            list_qb.push(" ORDER BY d.updated_at DESC ");
        }
        list_qb.push(" LIMIT ");
        list_qb.push_bind(limit);
        list_qb.push(" OFFSET ");
        list_qb.push_bind(offset);

        let rows = list_qb
            .build()
            .fetch_all(&self.pool)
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
        user_id: Option<Uuid>,
        query: &DocListQuery,
    ) -> Result<Vec<String>, ServerError> {
        let rows: Vec<String> = if let Some(uid) = user_id {
            sqlx::query_scalar(
                "SELECT DISTINCT t
                 FROM docs d, unnest(d.tags) AS t
                 WHERE d.trashed_at IS NULL
                   AND (d.owner_id = $1 OR EXISTS (SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = $1)
                        OR EXISTS (SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id = g.team_id
                                   WHERE g.doc_id = d.id AND tm.user_id = $1))
                   AND ($2::uuid IS NULL OR d.id=$2::uuid)
                   AND ($3::uuid IS NULL OR d.team_id=$3::uuid OR EXISTS (SELECT 1 FROM doc_team_grants g WHERE g.doc_id=d.id AND g.team_id=$3::uuid))
                 ORDER BY t ASC",
            )
            .bind(uid)
            .bind(query.token_doc_id)
            .bind(query.token_team_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_available_tags scoped",
                source,
            })?
        } else {
            sqlx::query_scalar(
                "SELECT DISTINCT t
                 FROM docs d, unnest(d.tags) AS t
                 WHERE d.trashed_at IS NULL
                 ORDER BY t ASC",
            )
            .fetch_all(&self.pool)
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
        let now = OffsetDateTime::now_utc();

        let db_error = |source| ServerError::DbQuery {
            context: "update_doc_meta",
            source,
        };
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let was_trashed: bool =
            sqlx::query_scalar("SELECT trashed_at IS NOT NULL FROM docs WHERE id=$1 FOR UPDATE")
                .bind(id)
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
             SET title = COALESCE($1, title),
                 tags = COALESCE($2, tags),
                 trashed_at = CASE WHEN $5::boolean IS NULL THEN trashed_at WHEN $5::boolean THEN COALESCE(trashed_at,$3) ELSE NULL END,
                 folder_id = CASE WHEN $6 THEN $7 ELSE folder_id END,
                 updated_at = $3
             WHERE id = $4",
        )
        .bind(&next_title)
        .bind(&next_tags)
        .bind(now)
        .bind(id)
        .bind(trashed)
        .bind(folder.is_some())
        .bind(folder.flatten())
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
        let now = OffsetDateTime::now_utc();
        let res = sqlx::query("UPDATE docs SET review_status = $1, updated_at = $2 WHERE id = $3")
            .bind(status.as_str())
            .bind(now)
            .bind(id)
            .execute(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        let res = sqlx::query(
            "UPDATE docs
             SET trashed_at = COALESCE(trashed_at, $1), updated_at = $1
             WHERE id = $2",
        )
        .bind(now)
        .bind(id)
        .execute(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        let res = sqlx::query(
            "UPDATE docs
             SET trashed_at = NULL, updated_at = $1
             WHERE id = $2",
        )
        .bind(now)
        .bind(id)
        .execute(&self.pool)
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
            " AS role FROM docs d JOIN users viewer ON viewer.id = $2 WHERE d.id = $1"
        ))
        .bind(doc_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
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
        let owner_row = sqlx::query(
            "SELECT d.id AS doc_id, u.id AS user_id, u.email, u.display_name, u.avatar_url,
                    u.color_index, d.created_at
             FROM docs d
             JOIN users u ON u.id = d.owner_id
             WHERE d.id = $1",
        )
        .bind(doc_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "list_doc_members owner",
            source,
        })?
        .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;

        let owner_id: Uuid =
            owner_row
                .try_get("user_id")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner user_id",
                    source,
                })?;
        let owner_created: OffsetDateTime =
            owner_row
                .try_get("created_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "decode owner created_at",
                    source,
                })?;

        let mut out = vec![DocMemberRecord {
            doc_id,
            user_id: owner_id,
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
            color_index: owner_row.try_get("color_index").map_err(|source| {
                ServerError::DbQuery {
                    context: "decode owner color_index",
                    source,
                }
            })?,
            role: Role::Owner,
            is_owner: true,
            created_at: format_rfc3339_utc(owner_created),
        }];

        let member_rows = sqlx::query(
            "SELECT m.doc_id, m.user_id, m.role, m.created_at,
                    u.email, u.display_name, u.avatar_url, u.color_index
             FROM doc_members m
             JOIN users u ON u.id = m.user_id
             WHERE m.doc_id = $1 AND m.user_id != $2
             ORDER BY m.created_at ASC",
        )
        .bind(doc_id)
        .bind(owner_id)
        .fetch_all(&self.pool)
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

        let now = OffsetDateTime::now_utc();
        let res = sqlx::query(
            "INSERT INTO doc_members (doc_id, user_id, role, added_by, created_at)
             SELECT $1, $2, $3, $4, $5
             WHERE EXISTS (SELECT 1 FROM docs d WHERE d.id = $1 AND d.trashed_at IS NULL FOR SHARE OF d)
             ON CONFLICT (doc_id, user_id) DO UPDATE SET
                 role = EXCLUDED.role,
                 added_by = EXCLUDED.added_by
             WHERE NOT $6 AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL FOR SHARE OF d)",
        )
        .bind(doc_id)
        .bind(user_id)
        .bind(role_to_db_str(role))
        .bind(added_by)
        .bind(now)
        .bind(if_missing)
        .execute(&self.pool)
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
             SET role = $1
             WHERE doc_id = $2 AND user_id = $3
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL FOR SHARE OF d)",
        )
        .bind(role_to_db_str(role))
        .bind(doc_id)
        .bind(user_id)
        .execute(&self.pool)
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
             WHERE doc_id = $1 AND user_id = $2
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = doc_members.doc_id AND d.trashed_at IS NULL FOR SHARE OF d)",
        )
        .bind(doc_id)
        .bind(user_id)
        .execute(&self.pool)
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
             WHERE m.doc_id = $1 AND m.user_id = $2",
        )
        .bind(doc_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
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
        let now = OffsetDateTime::now_utc();

        let res = sqlx::query(
            "INSERT INTO share_links
                (id, doc_id, label, token_hash, role, require_login, password_hash, expires_at, max_uses, use_count, created_by, created_at)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, 0, $10, $11
             WHERE EXISTS (SELECT 1 FROM docs d WHERE d.id = $2 AND d.trashed_at IS NULL FOR SHARE OF d)",
        )
        .bind(id)
        .bind(input.doc_id)
        .bind(&input.label)
        .bind(&input.token_hash)
        .bind(role_to_db_str(input.role))
        .bind(input.require_login)
        .bind(&input.password_hash)
        .bind(input.expires_at)
        .bind(input.max_uses)
        .bind(input.created_by)
        .bind(now)
        .execute(&self.pool)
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
            expires_at: input.expires_at.map(format_rfc3339_utc),
            max_uses: input.max_uses,
            use_count: 0,
            created_by: input.created_by,
            created_at: format_rfc3339_utc(now),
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
             WHERE doc_id = $1
             ORDER BY created_at DESC",
        )
        .bind(doc_id)
        .fetch_all(&self.pool)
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
             WHERE l.token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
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
             WHERE l.id = $1",
        )
        .bind(link_id)
        .fetch_optional(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "redeem_share_link_and_mint_grant begin",
                source,
            })?;

        let res = sqlx::query(
            "UPDATE share_links
             SET use_count = use_count + 1
             WHERE id = $1
               AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > $2)
               AND (max_uses IS NULL OR use_count < max_uses)
               AND EXISTS (
                   SELECT 1 FROM docs d WHERE d.id = share_links.doc_id AND d.trashed_at IS NULL FOR SHARE OF d
               )",
        )
        .bind(link_id)
        .bind(now)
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
             WHERE l.id = $1",
        )
        .bind(link_id)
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
            .unwrap_or_else(|| now + TimeDuration::days(default_ttl_days as i64));

        sqlx::query(
            "INSERT INTO share_link_grants (token_hash, share_link_id, doc_id, anon_id, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(grant_token_hash)
        .bind(redeemed.id)
        .bind(redeemed.doc_id)
        .bind(anon_id)
        .bind(now)
        .bind(grant_expires_at)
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
        let now = OffsetDateTime::now_utc();
        let res = sqlx::query(
            "UPDATE share_links
             SET revoked_at = COALESCE(revoked_at, $1)
             WHERE id = $2 AND doc_id = $3
               AND EXISTS (SELECT 1 FROM docs d WHERE d.id = share_links.doc_id AND d.trashed_at IS NULL FOR SHARE OF d)",
        )
        .bind(now)
        .bind(link_id)
        .bind(doc_id)
        .execute(&self.pool)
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
             WHERE g.token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "lookup_share_link_grant_by_hash",
            source,
        })?;

        row.map(row_to_share_link_grant_lookup).transpose()
    }

    // ---- Audit Logs ----

    pub async fn insert_audit_log(&self, entry: NewAuditLog) -> Result<i64, ServerError> {
        Self::insert_audit_log_with(&self.pool, entry).await
    }

    async fn insert_audit_log_with<'e>(
        executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
        entry: NewAuditLog,
    ) -> Result<i64, ServerError> {
        let now = OffsetDateTime::now_utc();
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO audit_logs
                (occurred_at, actor_user_id, actor_link_id, actor_anon_id, ip_addr, user_agent, doc_id, action, metadata, actor_token_id, actor_agent_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                     (SELECT t.name || ' · via ' || u.display_name FROM api_tokens t JOIN users u ON u.id = t.user_id WHERE t.id = $10))
             RETURNING id",
        )
        .bind(now)
        .bind(entry.actor_user_id)
        .bind(entry.actor_link_id)
        .bind(entry.actor_anon_id.as_deref())
        .bind(entry.ip_addr.as_deref())
        .bind(entry.user_agent.as_deref())
        .bind(entry.doc_id)
        .bind(&entry.action)
        .bind(sqlx::types::Json(&entry.metadata))
        .bind(entry.actor_token_id)
        .fetch_one(executor)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "insert_audit_log",
            source,
        })
    }

    pub async fn list_audit_logs(
        &self,
        query: &AuditLogQuery,
    ) -> Result<AuditLogPage, ServerError> {
        let limit = clamp_audit_limit(query.limit);
        let offset = i64::from(query.offset);
        let action_filter = query
            .action
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut count_qb: QueryBuilder<'_, Postgres> =
            QueryBuilder::new("SELECT COUNT(*) FROM audit_logs a WHERE 1=1 ");
        if let Some(did) = query.doc_id {
            count_qb.push(" AND a.doc_id = ");
            count_qb.push_bind(did);
        }
        if let Some(id) = query.actor_user_id {
            count_qb.push(" AND a.actor_user_id = ").push_bind(id);
        }
        if let Some(act) = action_filter {
            count_qb.push(" AND a.action = ");
            count_qb.push_bind(act);
        }
        let total: i64 = count_qb
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "list_audit_logs count",
                source,
            })?;

        let mut list_qb: QueryBuilder<'_, Postgres> = QueryBuilder::new(
            "SELECT a.id, a.occurred_at, a.actor_user_id, CAST(a.actor_token_id AS TEXT) AS actor_token_id, u.email AS actor_email,
                    COALESCE(a.actor_agent_name, u.display_name) AS actor_display_name, a.actor_link_id, a.actor_anon_id,
                    a.ip_addr, a.user_agent, a.doc_id, a.action, a.metadata
             FROM audit_logs a
             LEFT JOIN users u ON u.id = a.actor_user_id
             WHERE 1=1 ",
        );
        if let Some(did) = query.doc_id {
            list_qb.push(" AND a.doc_id = ");
            list_qb.push_bind(did);
        }
        if let Some(id) = query.actor_user_id {
            list_qb.push(" AND a.actor_user_id = ").push_bind(id);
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
            .fetch_all(&self.pool)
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
             WHERE d.id = $1",
        )
        .bind(doc_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "load_room_state snapshot",
            source,
        })?
        .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;

        let trashed_at: Option<OffsetDateTime> =
            meta.try_get("trashed_at")
                .map_err(|source| ServerError::DbQuery {
                    context: "load_room_state trashed_at",
                    source,
                })?;
        if trashed_at.is_some() {
            return Err(ServerError::DocTrashed(doc_id.to_string()));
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
                        COALESCE(u.color_index, 0::SMALLINT) AS author_color
                 FROM doc_updates du LEFT JOIN users u ON du.actor_user_id = u.id
                 WHERE du.doc_id = $1 AND seq > $2
                 ORDER BY seq ASC",
            )
            .bind(doc_id)
            .bind(last_seq)
            .fetch_all(&self.pool)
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
        let now = OffsetDateTime::now_utc();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "append_updates begin",
                source,
            })?;

        let mut last_seq: i64 = 0;
        if batch.is_empty() {
            last_seq = sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE(
                    (SELECT MAX(seq) FROM doc_updates WHERE doc_id = $1),
                    (SELECT last_seq FROM doc_snapshots WHERE doc_id = $1),
                    0
                 )",
            )
            .bind(doc_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "append_updates current seq",
                source,
            })?;
        } else {
            for upd in batch {
                last_seq = sqlx::query_scalar::<_, i64>(
                    "INSERT INTO doc_updates
                        (doc_id, snapshot_epoch, actor_user_id, actor_link_id, actor_key, update_blob, created_at, actor_name)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                     RETURNING seq",
                )
                .bind(doc_id)
                .bind(snapshot_epoch as i64)
                .bind(upd.actor_user_id)
                .bind(upd.actor_link_id)
                .bind(&upd.actor_key)
                .bind(&upd.update_blob)
                .bind(now)
                .bind(&upd.actor_name)
                .fetch_one(&mut *tx)
                .await
                .map_err(|source| ServerError::DbQuery {
                    context: "append_updates insert",
                    source,
                })?;
            }
        }

        sqlx::query(
            "UPDATE docs
             SET content_md = COALESCE($1, content_md),
                 open_suggestions_count = COALESCE($2, open_suggestions_count),
                 updated_at = $3
             WHERE id = $4",
        )
        .bind(content_md)
        .bind(open_suggestions_count)
        .bind(now)
        .bind(doc_id)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "append_updates update docs",
            source,
        })?;
        if let Some(markdown) = content_md {
            super::links::refresh_pg(&mut tx, doc_id, markdown).await?;
        }

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "append_updates commit",
            source,
        })?;

        Ok(last_seq)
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
        let now = OffsetDateTime::now_utc();
        let byte_size = input.snapshot_blob.len() as i32;

        let mut tx = self
            .pool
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
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (doc_id) DO UPDATE SET
                snapshot_epoch = EXCLUDED.snapshot_epoch,
                last_seq = EXCLUDED.last_seq,
                version_vector = EXCLUDED.version_vector,
                frontiers = EXCLUDED.frontiers,
                shallow_since_frontiers = EXCLUDED.shallow_since_frontiers,
                snapshot_blob = EXCLUDED.snapshot_blob,
                byte_size = EXCLUDED.byte_size,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(input.doc_id)
        .bind(input.snapshot_epoch as i64)
        .bind(input.last_seq)
        .bind(&input.version_vector)
        .bind(&input.frontiers)
        .bind(&input.shallow_since_frontiers)
        .bind(&input.snapshot_blob)
        .bind(byte_size)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot upsert",
            source,
        })?;

        sqlx::query("DELETE FROM doc_updates WHERE doc_id = $1 AND seq <= $2")
            .bind(input.doc_id)
            .bind(input.last_seq)
            .execute(&mut *tx)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "compact_room_snapshot prune doc_updates",
                source,
            })?;

        sqlx::query(
            "UPDATE docs
             SET content_md = COALESCE($1, content_md),
                 open_suggestions_count = COALESCE($2, open_suggestions_count),
                 updated_at = $3
             WHERE id = $4",
        )
        .bind(input.content_md.as_deref())
        .bind(input.open_suggestions_count)
        .bind(now)
        .bind(input.doc_id)
        .execute(&mut *tx)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot update docs",
            source,
        })?;
        if let Some(markdown) = input.content_md.as_deref() {
            super::links::refresh_pg(&mut tx, input.doc_id, markdown).await?;
        }

        let created = match version {
            Some(CompactionVersion::Auto(version)) => {
                // The docs UPDATE holds the same writer lock as version creation.
                let recent = self.demo_history_limits && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM doc_versions WHERE doc_id = $1 AND kind = 'auto' AND created_at > now() - interval '10 minutes')"
                ).bind(input.doc_id).fetch_one(&mut *tx).await.map_err(history_error("check automatic version interval"))?;
                if recent {
                    None
                } else {
                    Self::insert_version(&mut tx, input.doc_id, version, true).await?
                }
            }
            Some(CompactionVersion::Restore { version, audit }) => {
                sqlx::query("UPDATE docs SET restore_epoch = restore_epoch + 1 WHERE id = $1")
                    .bind(input.doc_id)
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
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM doc_updates WHERE doc_id = $1")
            .bind(doc_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "count_doc_updates",
                source,
            })
    }

    pub async fn get_doc_content_md(&self, doc_id: Uuid) -> Result<Option<String>, ServerError> {
        sqlx::query_scalar::<_, String>("SELECT content_md FROM docs WHERE id = $1")
            .bind(doc_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "get_doc_content_md",
                source,
            })
    }
}

fn append_pg_filters<'a>(
    qb: &mut QueryBuilder<'a, Postgres>,
    query: &DocListQuery,
    tag: Option<&'a str>,
    q: Option<&'a str>,
    user_id: Option<Uuid>,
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
        qb.push(" AND d.id=").push_bind(id);
    }
    for team_id in [query.team_id, query.token_team_id].into_iter().flatten() {
        qb.push(" AND (d.team_id = ")
            .push_bind(team_id)
            .push(" OR EXISTS (SELECT 1 FROM doc_team_grants g WHERE g.doc_id=d.id AND g.team_id=")
            .push_bind(team_id)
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
            qb.push(" AND d.folder_id = ").push_bind(folder);
        }
        FolderFilter::Within(folder) => {
            qb.push(" AND d.folder_id IN (WITH RECURSIVE sub(id, depth) AS (SELECT ")
                .push_bind(folder)
                .push("::uuid, 1 UNION ALL SELECT f.id, sub.depth + 1 FROM folders f JOIN sub ON f.parent_id = sub.id WHERE sub.depth < 64) SELECT id FROM sub) ");
        }
    }

    if let Some(tag_val) = tag {
        qb.push(" AND ");
        qb.push_bind(tag_val);
        qb.push(" = ANY(d.tags) ");
    }

    if let Some(tsq) = q {
        qb.push(" AND d.search_tsv @@ to_tsquery('english', ");
        qb.push_bind(tsq);
        qb.push(") ");
    }
}

fn row_to_user_record(row: PgRow) -> Result<UserRecord, ServerError> {
    Ok(UserRecord {
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode user id",
            source,
        })?,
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
        color_index: row
            .try_get("color_index")
            .map_err(|source| ServerError::DbQuery {
                context: "decode user color_index",
                source,
            })?,
        is_instance_admin: row.try_get("is_instance_admin").map_err(|source| {
            ServerError::DbQuery {
                context: "decode user is_instance_admin",
                source,
            }
        })?,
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

fn row_to_doc_record(row: PgRow) -> Result<DocRecord, ServerError> {
    let content_md: String = row
        .try_get("content_md")
        .map_err(|source| ServerError::DbQuery {
            context: "decode content_md",
            source,
        })?;
    let created_at: OffsetDateTime =
        row.try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode created_at",
                source,
            })?;
    let updated_at: OffsetDateTime =
        row.try_get("updated_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode updated_at",
                source,
            })?;
    let trashed_at: Option<OffsetDateTime> =
        row.try_get("trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode trashed_at",
                source,
            })?;

    Ok(DocRecord {
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode id",
            source,
        })?,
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
        tags: row.try_get("tags").map_err(|source| ServerError::DbQuery {
            context: "decode tags",
            source,
        })?,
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
        open_suggestions_count: row.try_get("open_suggestions_count").map_err(|source| {
            ServerError::DbQuery {
                context: "decode open_suggestions_count",
                source,
            }
        })?,
        open_comments_count: row.try_get("open_comments_count").map_err(|source| {
            ServerError::DbQuery {
                context: "decode open_comments_count",
                source,
            }
        })?,
        excerpt: make_excerpt(&content_md),
        owner_id: row
            .try_get("owner_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_id",
                source,
            })?,
        owner_name: row
            .try_get("owner_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_name",
                source,
            })?,
        team_slug: row.try_get("team_slug").map_err(super::team_db_error)?,
        team_name: row.try_get("team_name").map_err(super::team_db_error)?,
        team_id: row.try_get("team_id").map_err(super::team_db_error)?,
        owner_color_index: row.try_get("owner_color_index").map_err(|source| {
            ServerError::DbQuery {
                context: "decode owner_color_index",
                source,
            }
        })?,
        effective_role: row
            .try_get::<Option<String>, _>("effective_role")
            .ok()
            .flatten()
            .as_deref()
            .map(parse_db_role)
            .transpose()?,
        created_at: format_rfc3339_utc(created_at),
        updated_at: format_rfc3339_utc(updated_at),
        trashed_at: trashed_at.map(format_rfc3339_utc),
        folder_id: row
            .try_get("folder_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode folder_id",
                source,
            })?,
    })
}

fn row_to_doc_member_record(row: PgRow) -> Result<DocMemberRecord, ServerError> {
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode member role",
        source,
    })?;
    let created_at: OffsetDateTime =
        row.try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member created_at",
                source,
            })?;
    Ok(DocMemberRecord {
        doc_id: row
            .try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member doc_id",
                source,
            })?,
        user_id: row
            .try_get("user_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member user_id",
                source,
            })?,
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
        color_index: row
            .try_get("color_index")
            .map_err(|source| ServerError::DbQuery {
                context: "decode member color_index",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        is_owner: false,
        created_at: format_rfc3339_utc(created_at),
    })
}

fn row_to_share_link_record(row: PgRow) -> Result<ShareLinkRecord, ServerError> {
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode share_link role",
        source,
    })?;
    let password_hash: Option<String> =
        row.try_get("password_hash")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link password_hash",
                source,
            })?;
    let expires_at: Option<OffsetDateTime> =
        row.try_get("expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link expires_at",
                source,
            })?;
    let created_at: OffsetDateTime =
        row.try_get("created_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link created_at",
                source,
            })?;
    let revoked_at: Option<OffsetDateTime> =
        row.try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link revoked_at",
                source,
            })?;
    Ok(ShareLinkRecord {
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode share_link id",
            source,
        })?,
        doc_id: row
            .try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link doc_id",
                source,
            })?,
        label: row
            .try_get("label")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link label",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        require_login: row
            .try_get("require_login")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link require_login",
                source,
            })?,
        has_password: password_hash.is_some(),
        expires_at: expires_at.map(format_rfc3339_utc),
        max_uses: row
            .try_get("max_uses")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link max_uses",
                source,
            })?,
        use_count: row
            .try_get("use_count")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link use_count",
                source,
            })?,
        created_by: row
            .try_get("created_by")
            .map_err(|source| ServerError::DbQuery {
                context: "decode share_link created_by",
                source,
            })?,
        created_at: format_rfc3339_utc(created_at),
        revoked_at: revoked_at.map(format_rfc3339_utc),
    })
}

fn row_to_share_link_lookup(row: PgRow) -> Result<ShareLinkLookup, ServerError> {
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode lookup role",
        source,
    })?;
    let doc_trashed_at: Option<OffsetDateTime> =
        row.try_get("doc_trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup doc_trashed_at",
                source,
            })?;
    Ok(ShareLinkLookup {
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode lookup id",
            source,
        })?,
        doc_id: row
            .try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup doc_id",
                source,
            })?,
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
        require_login: row
            .try_get("require_login")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup require_login",
                source,
            })?,
        password_hash: row
            .try_get("password_hash")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup password_hash",
                source,
            })?,
        expires_at: row
            .try_get("expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup expires_at",
                source,
            })?,
        max_uses: row
            .try_get("max_uses")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup max_uses",
                source,
            })?,
        use_count: row
            .try_get("use_count")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup use_count",
                source,
            })?,
        revoked_at: row
            .try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode lookup revoked_at",
                source,
            })?,
    })
}

fn row_to_share_link_grant_lookup(row: PgRow) -> Result<ShareLinkGrantLookup, ServerError> {
    let role_raw: String = row.try_get("role").map_err(|source| ServerError::DbQuery {
        context: "decode grant role",
        source,
    })?;
    let doc_trashed_at: Option<OffsetDateTime> =
        row.try_get("doc_trashed_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant doc_trashed_at",
                source,
            })?;
    Ok(ShareLinkGrantLookup {
        share_link_id: row
            .try_get("share_link_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant share_link_id",
                source,
            })?,
        doc_id: row
            .try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant doc_id",
                source,
            })?,
        doc_trashed: doc_trashed_at.is_some(),
        anon_id: row
            .try_get("anon_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant anon_id",
                source,
            })?,
        grant_expires_at: row.try_get("grant_expires_at").map_err(|source| {
            ServerError::DbQuery {
                context: "decode grant expires_at",
                source,
            }
        })?,
        label: row
            .try_get("label")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant label",
                source,
            })?,
        role: parse_db_role(&role_raw)?,
        require_login: row
            .try_get("require_login")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant require_login",
                source,
            })?,
        link_expires_at: row
            .try_get("link_expires_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant link_expires_at",
                source,
            })?,
        revoked_at: row
            .try_get("revoked_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode grant revoked_at",
                source,
            })?,
    })
}

fn row_to_audit_log_entry(row: PgRow) -> Result<AuditLogEntry, ServerError> {
    let occurred_at: OffsetDateTime =
        row.try_get("occurred_at")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit occurred_at",
                source,
            })?;
    let meta: sqlx::types::Json<JsonValue> =
        row.try_get("metadata")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit metadata",
                source,
            })?;

    Ok(AuditLogEntry {
        actor_token_id: row
            .try_get::<Option<sqlx::types::Text<Uuid>>, _>("actor_token_id")
            .map_err(history_error("decode audit token id"))?
            .map(|id| id.0),
        id: row.try_get("id").map_err(|source| ServerError::DbQuery {
            context: "decode audit id",
            source,
        })?,
        occurred_at: format_rfc3339_utc(occurred_at),
        actor_user_id: row
            .try_get("actor_user_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_user_id",
                source,
            })?,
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
        actor_link_id: row
            .try_get("actor_link_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit actor_link_id",
                source,
            })?,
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
        doc_id: row
            .try_get("doc_id")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit doc_id",
                source,
            })?,
        action: row
            .try_get("action")
            .map_err(|source| ServerError::DbQuery {
                context: "decode audit action",
                source,
            })?,
        metadata: meta.0,
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.is_unique_violation(),
        _ => false,
    }
}
