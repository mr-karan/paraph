use std::time::Duration;

use sqlx::postgres::{PgPool, PgPoolOptions, PgRow};
use sqlx::{Postgres, QueryBuilder, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::{
    build_initial_doc_snapshot, build_postgres_fts_query, clamp_list_limit, format_rfc3339_utc,
    generate_slug, make_excerpt, normalize_tags, title_from_slug, validate_slug, validate_title,
    CompactionInput, CreateDocInput, DocListPage, DocListQuery, DocRecord, DocStatusFilter,
    LoadedRoomState, PendingWalUpdate, ReviewStatus, TailUpdate, DEFAULT_OWNER_COLOR_INDEX,
    DEFAULT_OWNER_EMAIL, DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME,
};

static PG_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/postgres");

#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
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

        PG_MIGRATOR
            .run(&pool)
            .await
            .map_err(|source| ServerError::DbMigrate {
                backend: "postgres",
                source,
            })?;

        let store = Self { pool };
        store.seed_default_owner().await?;
        Ok(store)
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
        let initial = build_initial_doc_snapshot()?;
        let now = OffsetDateTime::now_utc();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "create_doc begin",
                source,
            })?;

        let insert_res = sqlx::query(
            "INSERT INTO docs (id, slug, title, owner_id, tags, content_md, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)",
        )
        .bind(id)
        .bind(&slug)
        .bind(&title)
        .bind(owner_id)
        .bind(&tags)
        .bind(&initial.content_md)
        .bind(now)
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
             WHERE d.id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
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
                title: Some(title_from_slug(&clean_slug)),
                tags: Vec::new(),
                slug: Some(clean_slug.clone()),
                owner_id: None,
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
        let available_tags = self.list_available_tags().await?;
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
            query.status,
            trimmed_tag,
            pg_fts_query.as_deref(),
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
                    u.display_name AS owner_name, u.color_index AS owner_color_index,
                    d.created_at, d.updated_at, d.trashed_at
             FROM docs d
             JOIN users u ON u.id = d.owner_id ",
        );
        append_pg_filters(
            &mut list_qb,
            query.status,
            trimmed_tag,
            pg_fts_query.as_deref(),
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

    async fn list_available_tags(&self) -> Result<Vec<String>, ServerError> {
        let rows: Vec<String> = sqlx::query_scalar(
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
        let now = OffsetDateTime::now_utc();

        let res = sqlx::query(
            "UPDATE docs
             SET title = COALESCE($1, title),
                 tags = COALESCE($2, tags),
                 updated_at = $3
             WHERE id = $4 AND trashed_at IS NULL",
        )
        .bind(&next_title)
        .bind(&next_tags)
        .bind(now)
        .bind(id)
        .execute(&self.pool)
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

    pub async fn load_room_state(&self, doc_id: Uuid) -> Result<LoadedRoomState, ServerError> {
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
                "SELECT seq, update_blob
                 FROM doc_updates
                 WHERE doc_id = $1 AND seq > $2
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
                        (doc_id, snapshot_epoch, actor_user_id, actor_link_id, actor_key, update_blob, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     RETURNING seq",
                )
                .bind(doc_id)
                .bind(snapshot_epoch as i64)
                .bind(upd.actor_user_id)
                .bind(upd.actor_link_id)
                .bind(&upd.actor_key)
                .bind(&upd.update_blob)
                .bind(now)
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

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "append_updates commit",
            source,
        })?;

        Ok(last_seq)
    }

    pub async fn compact_room_snapshot(&self, input: CompactionInput) -> Result<(), ServerError> {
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

        tx.commit().await.map_err(|source| ServerError::DbQuery {
            context: "compact_room_snapshot commit",
            source,
        })?;

        Ok(())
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
    status: DocStatusFilter,
    tag: Option<&'a str>,
    q: Option<&'a str>,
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
        owner_name: row
            .try_get("owner_name")
            .map_err(|source| ServerError::DbQuery {
                context: "decode owner_name",
                source,
            })?,
        owner_color_index: row.try_get("owner_color_index").map_err(|source| {
            ServerError::DbQuery {
                context: "decode owner_color_index",
                source,
            }
        })?,
        created_at: format_rfc3339_utc(created_at),
        updated_at: format_rfc3339_utc(updated_at),
        trashed_at: trashed_at.map(format_rfc3339_utc),
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.is_unique_violation(),
        _ => false,
    }
}
