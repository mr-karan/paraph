use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{QueryBuilder, Row, Sqlite};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::{
    build_initial_doc_snapshot, build_sqlite_fts_query, clamp_list_limit, clamp_search_query,
    generate_slug, make_excerpt, normalize_tags, now_rfc3339_utc, title_from_slug, validate_slug,
    validate_title, CompactionInput, CreateDocInput, DocListPage, DocListQuery, DocRecord,
    DocStatusFilter, LoadedRoomState, PendingWalUpdate, ReviewStatus, TailUpdate,
    DEFAULT_OWNER_COLOR_INDEX, DEFAULT_OWNER_EMAIL, DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME,
};

static SQLITE_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/sqlite");

#[derive(Clone)]
pub struct SqliteStore {
    write_pool: SqlitePool,
    read_pool: SqlitePool,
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

        let is_memory = url == "sqlite::memory:"
            || url.contains(":memory:")
            || url.to_ascii_lowercase().contains("mode=memory");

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

            SQLITE_MIGRATOR
                .run(&write_pool)
                .await
                .map_err(|source| ServerError::DbMigrate {
                    backend: "sqlite",
                    source,
                })?;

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
            SQLITE_MIGRATOR
                .run(&write_pool)
                .await
                .map_err(|source| ServerError::DbMigrate {
                    backend: "sqlite",
                    source,
                })?;
        }

        let store = Self {
            write_pool,
            read_pool,
        };
        store.seed_default_owner().await?;
        Ok(store)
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

    pub async fn create_doc(&self, input: CreateDocInput) -> Result<DocRecord, ServerError> {
        let id = Uuid::now_v7();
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
        let initial = build_initial_doc_snapshot()?;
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

        let insert_res = sqlx::query(
            "INSERT INTO docs (id, slug, title, owner_id, tags, content_md, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        )
        .bind(&id_str)
        .bind(&slug)
        .bind(&title)
        .bind(&owner_str)
        .bind(&tags_json)
        .bind(&initial.content_md)
        .bind(&now)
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

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "create_doc commit",
            source,
        })?;

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
    }

    pub async fn get_doc_by_id(&self, id: Uuid) -> Result<Option<DocRecord>, ServerError> {
        let row = sqlx::query(
            "SELECT d.id, d.slug, d.title, d.tags, d.review_status, d.restore_epoch,
                    d.open_suggestions_count, d.open_comments_count, d.content_md,
                    u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at
             FROM docs d
             JOIN users u ON u.id = d.owner_id
             WHERE d.id = ?1",
        )
        .bind(id.to_string())
        .fetch_optional(&self.read_pool)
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
                    u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at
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
                title: Some(title_from_slug(&clean_slug)),
                tags: Vec::new(),
                slug: Some(clean_slug.clone()),
                owner_id: None,
            })
            .await;

        match created {
            Ok(doc) => Ok(doc),
            Err(ServerError::SlugConflict(_)) => {
                // Concurrent WS upgrade raced on creating the same slug; re-fetch cleanly.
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
        let available_tags = self.list_available_tags().await?;
        let trimmed_q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let trimmed_tag = query
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = clamp_list_limit(query.limit);
        let offset = i64::from(query.offset);

        // Distinguish active FTS5 search vs non-search vs Trash search.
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
            query.status,
            trimmed_tag,
            fts_expr.as_deref(),
            trash_q.as_deref(),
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
                    u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at
             FROM docs d
             JOIN users u ON u.id = d.owner_id ",
        );
        if fts_expr.is_some() {
            list_qb.push("INNER JOIN docs_fts ON docs_fts.rowid = d.rowid ");
        }
        append_sqlite_filters(
            &mut list_qb,
            query.status,
            trimmed_tag,
            fts_expr.as_deref(),
            trash_q.as_deref(),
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

    async fn list_available_tags(&self) -> Result<Vec<String>, ServerError> {
        let rows: Vec<String> = sqlx::query_scalar(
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
        })?;
        Ok(rows)
    }

    pub async fn update_doc_meta(
        &self,
        id: Uuid,
        title: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<DocRecord, ServerError> {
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

        let res = sqlx::query(
            "UPDATE docs
             SET title = COALESCE(?1, title),
                 tags = COALESCE(?2, tags),
                 updated_at = ?3
             WHERE id = ?4 AND trashed_at IS NULL",
        )
        .bind(&next_title)
        .bind(&next_tags_json)
        .bind(&now)
        .bind(id.to_string())
        .execute(&self.write_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "update_doc_meta",
            source,
        })?;

        if res.rows_affected() == 0 {
            return match self.get_doc_by_id(id).await? {
                Some(doc) if doc.trashed_at.is_some() => {
                    Err(ServerError::DocTrashed(id.to_string()))
                }
                _ => Err(ServerError::DocNotFound(id.to_string())),
            };
        }

        self.get_doc_by_id(id)
            .await?
            .ok_or_else(|| ServerError::DocNotFound(id.to_string()))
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

    pub async fn load_room_state(&self, doc_id: Uuid) -> Result<LoadedRoomState, ServerError> {
        let id_str = doc_id.to_string();
        let meta = sqlx::query(
            "SELECT d.restore_epoch,
                    d.trashed_at,
                    s.snapshot_epoch,
                    s.last_seq,
                    s.snapshot_blob,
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
                "SELECT seq, update_blob
                 FROM doc_updates
                 WHERE doc_id = ?1 AND seq > ?2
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
                tail_updates.push(TailUpdate { seq, update_blob });
            }
        }

        Ok(LoadedRoomState {
            doc_id,
            snapshot_epoch: snapshot_epoch.max(0) as u64,
            restore_epoch: restore_epoch.max(0) as u64,
            last_seq,
            snapshot_blob,
            tail_updates,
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
                    (doc_id, seq, snapshot_epoch, actor_user_id, actor_link_id, actor_key, update_blob, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .bind(&id_str)
            .bind(current_seq)
            .bind(snapshot_epoch as i64)
            .bind(upd.actor_user_id.map(|u| u.to_string()))
            .bind(upd.actor_link_id.map(|u| u.to_string()))
            .bind(&upd.actor_key)
            .bind(&upd.update_blob)
            .bind(&now)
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

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "append_updates commit",
            source,
        })?;

        Ok(current_seq)
    }

    pub async fn compact_room_snapshot(&self, input: CompactionInput) -> Result<(), ServerError> {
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

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot commit",
            source,
        })?;

        Ok(())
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

fn append_sqlite_filters<'a>(
    qb: &mut QueryBuilder<'a, Sqlite>,
    status: DocStatusFilter,
    tag: Option<&'a str>,
    fts_expr: Option<&'a str>,
    trash_q: Option<&'a str>,
) {
    if status == DocStatusFilter::Trash {
        qb.push(" WHERE d.trashed_at IS NOT NULL ");
    } else {
        qb.push(" WHERE d.trashed_at IS NULL ");
    }

    if let Some(review_status) = status.review_status_filter() {
        qb.push(" AND d.review_status = ");
        qb.push_bind(review_status);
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

fn row_to_doc_record(row: sqlx::sqlite::SqliteRow) -> Result<DocRecord, ServerError> {
    let id_str: String = row.try_get("id").map_err(|source| ServerError::DbQuery {
        context: "decode doc id",
        source,
    })?;
    let id = Uuid::parse_str(&id_str).map_err(|err| ServerError::DbQuery {
        context: "decode doc id uuid",
        source: sqlx::Error::Decode(Box::new(err)),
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
        id,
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
        owner_name: row
            .try_get("owner_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_name",
                source,
            })?,
        owner_color_index: owner_color_index as i16,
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
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.is_unique_violation(),
        _ => false,
    }
}
