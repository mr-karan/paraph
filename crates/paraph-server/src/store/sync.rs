//! Coordination between `paraph serve` and `paraph git-sync`, which both write documents.
//!
//! A server holds a shared lock for its lifetime; git-sync needs the exclusive lock, so the two
//! never write the same database at once. SQLite uses an advisory lock on a file beside the
//! database, Postgres a session advisory lock on a dedicated connection.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

use sqlx::{Connection as _, PgConnection};
use uuid::Uuid;

use super::links::LinkIndex as _;
use super::{CompactionInput, DbStore};
use crate::error::ServerError;

/// How long a busy SQLite lock is retried before it is reported as held.
const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(1);

/// Postgres advisory lock key shared by every Paraph process ("paraphSY").
const ADVISORY_KEY: i64 = 0x7061_7261_7068_5359;

enum Holder {
    File {
        _file: File,
    },
    Postgres {
        conn: PgConnection,
        exclusive: bool,
    },
    /// In-memory SQLite has no other process to coordinate with.
    Unshared,
}

impl Holder {
    /// Explicitly unlocks and closes PostgreSQL sessions so lock handoff does not race async drop.
    async fn release(self) {
        if let Self::Postgres {
            mut conn,
            exclusive,
        } = self
        {
            let sql = if exclusive {
                "SELECT pg_advisory_unlock($1)"
            } else {
                "SELECT pg_advisory_unlock_shared($1)"
            };
            let _: Result<bool, _> = sqlx::query_scalar(sql)
                .bind(ADVISORY_KEY)
                .fetch_one(&mut conn)
                .await;
            let _ = conn.close().await;
        }
    }
}

/// Held by a running server. Calling `release` (or dropping) frees the lock.
pub struct ServeLock {
    holder: Holder,
}

impl ServeLock {
    pub async fn release(self) {
        self.holder.release().await;
    }
}

/// Held by a writing git-sync run. Calling `release` (or dropping) frees the lock.
pub(crate) struct SyncLock {
    holder: Holder,
}

impl SyncLock {
    pub(crate) async fn release(self) {
        self.holder.release().await;
    }
}

fn busy(exclusive: bool) -> ServerError {
    ServerError::Conflict {
        code: "DATABASE_BUSY",
        message: if exclusive {
            "another paraph serve or git-sync is using this database. Stop paraph serve \
             (or wait for the other git-sync) and rerun, or pass --dry-run to preview"
                .into()
        } else {
            "paraph git-sync is writing this database. Start paraph serve after it finishes".into()
        },
    }
}

fn lock_error(err: std::io::Error) -> ServerError {
    ServerError::Storage(format!("acquire database lock: {err}"))
}

/// Takes an advisory lock on `path`, creating the lock file if needed.
pub(crate) fn lock_file(path: &Path, exclusive: bool) -> Result<File, ServerError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(lock_error)?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(busy(exclusive)),
        Err(TryLockError::Error(err)) => Err(lock_error(err)),
    }
}

/// Snapshot and WAL state observed before a document is read, compared again before writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMarker {
    snapshot: Option<(i64, i64, String)>,
    max_seq: i64,
}

const MARKER: &str = "SELECT s.snapshot_epoch, s.last_seq, CAST(s.updated_at AS TEXT),
        (SELECT COALESCE(MAX(u.seq), 0) FROM doc_updates u WHERE u.doc_id = d.id)
     FROM docs d LEFT JOIN doc_snapshots s ON s.doc_id = d.id WHERE d.id = $1";

type MarkerRow = (Option<i64>, Option<i64>, Option<String>, i64);

fn marker(row: MarkerRow) -> SnapshotMarker {
    let (epoch, last_seq, updated_at, max_seq) = row;
    SnapshotMarker {
        snapshot: epoch
            .zip(last_seq)
            .zip(updated_at)
            .map(|((e, s), u)| (e, s, u)),
        max_seq,
    }
}

fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "git-sync snapshot replacement",
        source,
    }
}

impl DbStore {
    /// Shared lock for the lifetime of `paraph serve`.
    pub async fn serve_lock(&self) -> Result<ServeLock, ServerError> {
        self.lock(false).await.map(|holder| ServeLock { holder })
    }

    pub(crate) async fn demo_lock(&self) -> Result<ServeLock, ServerError> {
        self.lock(true).await.map(|holder| ServeLock { holder })
    }

    pub(crate) async fn sync_lock(&self) -> Result<SyncLock, ServerError> {
        self.lock(true).await.map(|holder| SyncLock { holder })
    }

    async fn lock(&self, exclusive: bool) -> Result<Holder, ServerError> {
        match self {
            Self::Sqlite(db) => {
                let Some(path) = &db.lock_path else {
                    return Ok(Holder::Unshared);
                };
                // A child process forked by this process shares the lock's file description
                // until it execs, so a lock released a moment ago can still look held. A lock
                // that is really held stays held past this short wait.
                let deadline = std::time::Instant::now() + LOCK_PATIENCE;
                loop {
                    match lock_file(path, exclusive) {
                        Err(ServerError::Conflict {
                            code: "DATABASE_BUSY",
                            ..
                        }) if std::time::Instant::now() < deadline => {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                        result => return result.map(|_file| Holder::File { _file }),
                    }
                }
            }
            Self::Postgres(db) => {
                let mut conn = db.pool.acquire().await.map_err(db_error)?.detach();
                let sql = if exclusive {
                    "SELECT pg_try_advisory_lock($1)"
                } else {
                    "SELECT pg_try_advisory_lock_shared($1)"
                };
                let acquired: bool = sqlx::query_scalar(sql)
                    .bind(ADVISORY_KEY)
                    .fetch_one(&mut conn)
                    .await
                    .map_err(db_error)?;
                if !acquired {
                    let _ = conn.close().await;
                    return Err(busy(exclusive));
                }
                Ok(Holder::Postgres { conn, exclusive })
            }
        }
    }

    pub async fn snapshot_marker(&self, doc: Uuid) -> Result<SnapshotMarker, ServerError> {
        let row: Option<MarkerRow> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(MARKER)
                .bind(id(doc))
                .fetch_optional(pool)
                .await
                .map_err(db_error)?
        });
        row.map(marker)
            .ok_or_else(|| ServerError::DocNotFound(doc.to_string()))
    }

    /// Replaces a document's snapshot, prunes the WAL it covers, and refreshes its Markdown and
    /// links, but only if neither the snapshot nor the WAL changed since `expected` was read.
    pub async fn replace_snapshot(
        &self,
        input: CompactionInput,
        expected: &SnapshotMarker,
    ) -> Result<(), ServerError> {
        let postgres = matches!(self, Self::Postgres(_));
        let doc = input.doc_id;
        database!(self, write_pool, |pool, id, now| {
            let mut tx = pool
                .begin_with(if postgres { "BEGIN" } else { "BEGIN IMMEDIATE" })
                .await
                .map_err(db_error)?;
            // Room WAL appends update the docs row, so they queue behind this lock.
            let lock = if postgres {
                "SELECT trashed_at IS NULL FROM docs WHERE id = $1 FOR NO KEY UPDATE"
            } else {
                "SELECT trashed_at IS NULL FROM docs WHERE id = $1"
            };
            let active: Option<bool> = sqlx::query_scalar(lock)
                .bind(id(doc))
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
            match active {
                Some(true) => {}
                Some(false) => return Err(ServerError::DocTrashed(doc.to_string())),
                None => return Err(ServerError::DocNotFound(doc.to_string())),
            }
            let current: MarkerRow = sqlx::query_as(MARKER)
                .bind(id(doc))
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
            if marker(current) != *expected {
                return Err(ServerError::Conflict {
                    code: "DOCUMENT_CHANGED",
                    message: format!(
                        "document {doc} changed while git-sync was applying an edit. Rerun git-sync"
                    ),
                });
            }
            sqlx::query(
                "INSERT INTO doc_snapshots
                    (doc_id, snapshot_epoch, last_seq, version_vector, frontiers,
                     shallow_since_frontiers, snapshot_blob, byte_size, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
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
            .bind(id(doc))
            .bind(input.snapshot_epoch as i64)
            .bind(input.last_seq)
            .bind(&input.version_vector)
            .bind(&input.frontiers)
            .bind(&input.shallow_since_frontiers)
            .bind(&input.snapshot_blob)
            .bind(input.snapshot_blob.len() as i32)
            .bind(now())
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
            sqlx::query("DELETE FROM doc_updates WHERE doc_id = $1 AND seq <= $2")
                .bind(id(doc))
                .bind(input.last_seq)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            sqlx::query(
                "UPDATE docs SET content_md = COALESCE($1, content_md),
                    open_suggestions_count = COALESCE($2, open_suggestions_count), updated_at = $3
                 WHERE id = $4",
            )
            .bind(input.content_md.as_deref())
            .bind(input.open_suggestions_count)
            .bind(now())
            .bind(id(doc))
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
            if let Some(markdown) = input.content_md.as_deref() {
                tx.refresh_links(doc, markdown).await?;
            }
            tx.commit().await.map_err(db_error)
        })
    }
}
