use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::versions::{history_error, NewVersion, StoredVersion, VersionSummary};
use crate::store::MAX_LIST_LIMIT;

use super::SqliteStore;

const SUMMARY: &str = "CAST(id AS TEXT) AS id, version_num, label, kind, snapshot_epoch,
    authors_summary, CAST(created_by AS TEXT) AS created_by, CAST(created_by_token_id AS TEXT) AS created_by_token_id,
    created_by_agent_name, created_at";

impl SqliteStore {
    pub(in crate::store) async fn list_versions(
        &self,
        doc_id: Uuid,
        before: Option<i32>,
    ) -> Result<Vec<VersionSummary>, ServerError> {
        sqlx::query_as(&format!(
            "SELECT {SUMMARY} FROM doc_versions WHERE doc_id = ?1
             AND (CAST(?2 AS INTEGER) IS NULL OR version_num < ?2) ORDER BY version_num DESC LIMIT ?3"
        ))
        .bind(doc_id.to_string())
        .bind(before)
        .bind(i64::from(MAX_LIST_LIMIT))
        .fetch_all(&self.read_pool)
        .await
        .map_err(history_error("list versions"))
    }

    pub(in crate::store) async fn get_version(
        &self,
        doc_id: Uuid,
        id: Uuid,
    ) -> Result<Option<StoredVersion>, ServerError> {
        sqlx::query_as(&format!(
            "SELECT {SUMMARY}, frontiers, pm_json_zstd, content_md_zstd
             FROM doc_versions WHERE doc_id = ?1 AND id = ?2"
        ))
        .bind(doc_id.to_string())
        .bind(id.to_string())
        .fetch_optional(&self.read_pool)
        .await
        .map_err(history_error("get version"))
    }

    pub(in crate::store) async fn create_version(
        &self,
        doc_id: Uuid,
        version: NewVersion,
        only_changed: bool,
    ) -> Result<VersionSummary, ServerError> {
        let mut tx = self
            .write_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(history_error("begin create version"))?;
        Self::lock_history_doc(&mut tx, doc_id).await?;
        let created = Self::insert_version(&mut tx, doc_id, version, only_changed)
            .await?
            .ok_or_else(|| ServerError::Conflict {
                code: "VERSION_UNCHANGED",
                message: "Document unchanged since the last version.".into(),
            })?;
        tx.commit()
            .await
            .map_err(history_error("commit create version"))?;
        Ok(created)
    }

    pub(super) async fn lock_history_doc(
        tx: &mut Transaction<'_, Sqlite>,
        doc_id: Uuid,
    ) -> Result<(), ServerError> {
        let active: Option<bool> =
            sqlx::query_scalar("SELECT trashed_at IS NULL FROM docs WHERE id = ?1")
                .bind(doc_id.to_string())
                .fetch_optional(&mut **tx)
                .await
                .map_err(history_error("lock document history"))?;
        match active {
            Some(true) => Ok(()),
            Some(false) => Err(ServerError::DocTrashed(doc_id.to_string())),
            None => Err(ServerError::DocNotFound(doc_id.to_string())),
        }
    }

    pub(super) async fn insert_version(
        tx: &mut Transaction<'_, Sqlite>,
        doc_id: Uuid,
        version: NewVersion,
        only_changed: bool,
    ) -> Result<Option<VersionSummary>, ServerError> {
        sqlx::query_as(&format!(
            "INSERT INTO doc_versions
                (id, doc_id, version_num, label, kind, snapshot_epoch, version_vector, frontiers,
                 frontiers_hash, pm_json_zstd, content_md_zstd, authors_summary, created_by, created_by_token_id, created_by_agent_name)
             SELECT ?1, ?2,
                (SELECT COALESCE(MAX(version_num), 0) + 1 FROM doc_versions WHERE doc_id = ?2),
                ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?14,
                (SELECT t.name || ' · via ' || u.display_name FROM api_tokens t JOIN users u ON u.id = t.user_id WHERE t.id = ?14)
             WHERE NOT ?13 OR NOT EXISTS (
                SELECT 1 FROM (
                    SELECT frontiers FROM doc_versions WHERE doc_id = ?2
                    ORDER BY version_num DESC LIMIT 1
                ) AS latest WHERE latest.frontiers = ?7
             )
             RETURNING {SUMMARY}"
        ))
        .bind(version.id.to_string())
        .bind(doc_id.to_string())
        .bind(version.label)
        .bind(version.kind.as_str())
        .bind(version.snapshot_epoch)
        .bind(version.version_vector)
        .bind(version.frontiers)
        .bind(version.frontiers_hash.as_slice())
        .bind(version.pm_json_zstd)
        .bind(version.content_md_zstd)
        .bind(sqlx::types::Json(version.authors_summary))
        .bind(version.created_by.map(|id| id.to_string()))
        .bind(only_changed)
        .bind(version.created_by_token_id.map(|id| id.to_string()))
        .fetch_optional(&mut **tx)
        .await
        .map_err(history_error("insert version"))
    }
}
