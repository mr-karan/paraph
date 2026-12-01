use uuid::Uuid;

use super::SqliteStore;
use crate::error::ServerError;
use crate::store::{attachments::Attachment, NewAuditLog};

const SELECT_ATTACHMENT: &str = "SELECT id, doc_id, sha256_hex, mime_type, byte_size,
    original_filename FROM attachments";

impl SqliteStore {
    pub(crate) async fn insert_attachment(
        &self,
        row: &Attachment,
        audit: NewAuditLog,
    ) -> Result<(), ServerError> {
        let context = "insert_attachment";
        let db_error = |source| ServerError::DbQuery { context, source };
        let mut tx = self.write_pool.begin().await.map_err(db_error)?;
        sqlx::query(
            "INSERT INTO attachments
                (id, doc_id, sha256_hex, mime_type, byte_size, original_filename, uploaded_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(row.id.0.to_string())
        .bind(row.doc_id.0.to_string())
        .bind(&row.sha256_hex)
        .bind(&row.mime_type)
        .bind(row.byte_size)
        .bind(&row.original_filename)
        .bind(audit.actor_user_id.map(|id| id.to_string()))
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        Self::insert_audit_log_with(&mut *tx, audit).await?;
        tx.commit().await.map_err(db_error)
    }

    pub(crate) async fn get_attachment(&self, id: Uuid) -> Result<Option<Attachment>, ServerError> {
        sqlx::query_as(&format!("{SELECT_ATTACHMENT} WHERE id = ?1"))
            .bind(id.to_string())
            .fetch_optional(&self.read_pool)
            .await
            .map_err(|source| ServerError::DbQuery {
                context: "get_attachment",
                source,
            })
    }

    pub(crate) async fn list_attachments(
        &self,
        doc_id: Uuid,
        limit: i64,
    ) -> Result<Vec<Attachment>, ServerError> {
        sqlx::query_as(&format!(
            "{SELECT_ATTACHMENT} WHERE doc_id = ?1 ORDER BY id LIMIT ?2"
        ))
        .bind(doc_id.to_string())
        .bind(limit)
        .fetch_all(&self.read_pool)
        .await
        .map_err(|source| ServerError::DbQuery {
            context: "list_attachments",
            source,
        })
    }
}
