use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sqlx::types::Text;
use uuid::Uuid;

use super::{DbStore, NewAuditLog};
use crate::config::MAX_ATTACHMENT_BYTES;
use crate::error::ServerError;
use crate::files::{sha256_hex, valid_sha256, AtomicFile};

#[derive(sqlx::FromRow)]
pub(crate) struct Attachment {
    pub id: Text<Uuid>,
    pub doc_id: Text<Uuid>,
    pub sha256_hex: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub original_filename: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadedAttachment {
    pub id: Uuid,
    pub url: String,
    pub sha256_hex: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub original_filename: String,
}

impl From<Attachment> for UploadedAttachment {
    fn from(row: Attachment) -> Self {
        Self {
            id: row.id.0,
            url: format!("/api/v1/attachments/{}", row.id.0),
            sha256_hex: row.sha256_hex,
            mime_type: row.mime_type,
            byte_size: row.byte_size,
            original_filename: row.original_filename,
        }
    }
}

impl DbStore {
    pub(crate) async fn insert_attachment(
        &self,
        attachment: &Attachment,
        audit: NewAuditLog,
    ) -> Result<(), ServerError> {
        match self {
            Self::Sqlite(store) => store.insert_attachment(attachment, audit).await,
            Self::Postgres(store) => store.insert_attachment(attachment, audit).await,
        }
    }

    pub(crate) async fn attachment_is_referenced(&self, hash: &str) -> Result<bool, ServerError> {
        let result = match self {
            Self::Sqlite(store) => {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE sha256_hex = ?1)")
                    .bind(hash)
                    .fetch_one(&store.read_pool)
                    .await
            }
            Self::Postgres(store) => {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE sha256_hex = $1)")
                    .bind(hash)
                    .fetch_one(&store.pool)
                    .await
            }
        };
        result.map_err(|source| ServerError::DbQuery {
            context: "attachment_is_referenced",
            source,
        })
    }

    pub(crate) async fn get_attachment(&self, id: Uuid) -> Result<Option<Attachment>, ServerError> {
        match self {
            Self::Sqlite(store) => store.get_attachment(id).await,
            Self::Postgres(store) => store.get_attachment(id).await,
        }
    }

    pub(crate) async fn list_attachments(
        &self,
        doc_id: Uuid,
        limit: i64,
    ) -> Result<Vec<Attachment>, ServerError> {
        match self {
            Self::Sqlite(store) => store.list_attachments(doc_id, limit).await,
            Self::Postgres(store) => store.list_attachments(doc_id, limit).await,
        }
    }
}

pub(crate) fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF")
        && matches!(
            bytes.get(8..16),
            Some(b"WEBPVP8 " | b"WEBPVP8L" | b"WEBPVP8X")
        )
    {
        Some("image/webp")
    } else {
        None
    }
}

pub(crate) fn blob_path(data_dir: &Path, hash: &str) -> Result<PathBuf, ServerError> {
    if !valid_sha256(hash) {
        return Err(ServerError::Storage("invalid attachment SHA-256".into()));
    }
    Ok(data_dir.join("attachments").join(&hash[..2]).join(hash))
}

pub(crate) fn write_blob(data_dir: &Path, hash: &str, bytes: &[u8]) -> Result<bool, ServerError> {
    let path = blob_path(data_dir, hash)?;
    let write = || -> std::io::Result<bool> {
        fs::create_dir_all(path.parent().expect("blob path has a shard directory"))?;
        let (temp, mut file) = AtomicFile::new(&path)?;
        file.write_all(bytes)?;
        temp.publish(file)
    };
    let created = write().map_err(|err| {
        ServerError::Storage(format!(
            "write attachment {hash}: {err}. Check the storage.data_dir path and permissions"
        ))
    })?;
    if !created {
        read_blob(data_dir, hash)?;
    }
    Ok(created)
}

pub(crate) fn lock_blob_shard(data_dir: &Path, hash: &str) -> Result<File, ServerError> {
    // Keep a stable lock inode per shard so a failed upload and a concurrent
    // retry cannot race between publishing the file and inserting a row.
    let dir = data_dir.join("attachment-locks");
    let lock = || {
        fs::create_dir_all(&dir)?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(&hash[..2]))?;
        file.lock()?;
        Ok::<_, std::io::Error>(file)
    };
    lock().map_err(|err| ServerError::Storage(format!("lock attachment shard: {err}")))
}

pub(crate) fn read_blob(data_dir: &Path, hash: &str) -> Result<Vec<u8>, ServerError> {
    let path = blob_path(data_dir, hash)?;
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| {
            file.take(MAX_ATTACHMENT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|err| ServerError::Storage(format!("read attachment {hash}: {err}")))?;
    if bytes.len() > MAX_ATTACHMENT_BYTES || sha256_hex(&bytes) != hash {
        return Err(ServerError::Storage(format!(
            "attachment {hash} failed its size or SHA-256 check"
        )));
    }
    Ok(bytes)
}

impl Attachment {
    pub(crate) fn read(&self, data_dir: &Path) -> Result<Vec<u8>, ServerError> {
        let bytes = read_blob(data_dir, &self.sha256_hex)?;
        if i64::try_from(bytes.len()).ok() != Some(self.byte_size)
            || sniff_image(&bytes) != Some(self.mime_type.as_str())
        {
            return Err(ServerError::Storage(format!(
                "attachment {} does not match its size or media type",
                self.id.0
            )));
        }
        Ok(bytes)
    }
}
