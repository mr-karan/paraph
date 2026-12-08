use uuid::Uuid;

use crate::error::ServerError;
use crate::store::approvals::{
    ApprovalState, ApprovalWrite, Nomination, ReviewDecision, ReviewDocument, ReviewerAttestation,
};
use crate::store::versions::history_error;
use crate::store::NewAuditLog;

use super::SqliteStore;

impl SqliteStore {
    pub(in crate::store) async fn reviewer_attestations(
        &self,
        doc_id: Uuid,
    ) -> Result<Vec<ReviewerAttestation>, ServerError> {
        Self::reviewer_attestations_with(&self.read_pool, doc_id).await
    }

    async fn reviewer_attestations_with<'e>(
        executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
        doc_id: Uuid,
    ) -> Result<Vec<ReviewerAttestation>, ServerError> {
        sqlx::query_as(
            "SELECT CAST(a.id AS TEXT) AS id, CAST(a.reviewer_id AS TEXT) AS reviewer_id,
                    COALESCE(a.decided_by_agent_name, u.display_name) AS reviewer_name, u.color_index,
                    CAST(a.decided_by_token_id AS TEXT) AS decided_by_token_id,
                    CAST(a.requested_by AS TEXT) AS requested_by, a.status,
                    CAST(a.version_id AS TEXT) AS version_id, a.note,
                    a.requested_at AS requested_at, a.decided_at AS decided_at
                    , v.version_num, v.frontiers, v.frontiers_hash, v.pm_json_zstd
             FROM doc_approvals a JOIN users u ON u.id = a.reviewer_id
             LEFT JOIN doc_versions v ON v.id = a.version_id AND v.doc_id = a.doc_id
                 AND v.kind = 'approval' AND v.frontiers_hash = a.frontiers_hash
             WHERE a.doc_id = ?1 ORDER BY a.requested_at, a.reviewer_id",
        )
        .bind(doc_id.to_string())
        .fetch_all(executor)
        .await
        .map_err(history_error("list document reviewers"))
    }

    pub(in crate::store) async fn write_approval(
        &self,
        doc_id: Uuid,
        actor_id: Uuid,
        write: ApprovalWrite,
        mut audit: NewAuditLog,
        document: &ReviewDocument<'_>,
    ) -> Result<ApprovalState, ServerError> {
        let mut tx = self
            .write_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(history_error("begin approval mutation"))?;
        Self::lock_history_doc(&mut tx, doc_id).await?;
        match write {
            ApprovalWrite::Request { reviewer_ids } => {
                let nominations: Vec<_> =
                    reviewer_ids.iter().copied().map(Nomination::new).collect();
                let changed = sqlx::query(
                    "INSERT INTO doc_approvals (id, doc_id, reviewer_id, requested_by, status)
                     SELECT json_extract(r.value, '$.id'), d.id, u.id, ?2, 'pending'
                     FROM json_each(?3) AS r
                     JOIN users u ON u.id = json_extract(r.value, '$.reviewer_id')
                     JOIN docs d ON d.id = ?1
                     WHERE d.owner_id = u.id OR EXISTS (
                         SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = u.id
                         AND m.role IN ('comment', 'suggest', 'edit')
                     ) OR EXISTS (
                         SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id = g.team_id
                         WHERE g.doc_id = d.id AND tm.user_id = u.id
                         AND g.role IN ('comment', 'suggest', 'edit')
                         AND NOT EXISTS (SELECT 1 FROM doc_members o WHERE o.doc_id = d.id AND o.user_id = u.id AND o.role = 'owner')
                     )
                     ON CONFLICT (doc_id, reviewer_id) DO UPDATE SET
                         requested_by = excluded.requested_by, requested_at = excluded.requested_at,
                         status = 'pending', decided_by_token_id = NULL, decided_by_agent_name = NULL, decided_at = NULL, version_id = NULL,
                         frontiers_hash = NULL, note = NULL",
                )
                .bind(doc_id.to_string())
                .bind(actor_id.to_string())
                .bind(sqlx::types::Json(&nominations))
                .execute(&mut *tx)
                .await
                .map_err(history_error("request document review"))?;
                if changed.rows_affected() != nominations.len() as u64 {
                    return Err(ServerError::InvalidInput {
                        code: "INVALID_REVIEWER",
                        message: "each reviewer needs comment access to this document".into(),
                    });
                }
                sqlx::query("DELETE FROM doc_approvals WHERE doc_id = ?1 AND NOT (reviewer_id IN (SELECT value FROM json_each(?2)))")
                    .bind(doc_id.to_string())
                    .bind(sqlx::types::Json(&reviewer_ids))
                    .execute(&mut *tx)
                    .await
                    .map_err(history_error("remove reviewers from previous round"))?;
            }
            ApprovalWrite::Submit {
                decision,
                note,
                version,
            } => {
                let status = match decision {
                    ReviewDecision::Approved => "approved",
                    ReviewDecision::ChangesRequested => "changes_requested",
                };
                let mut version_id = version.as_ref().map(|version| version.id.to_string());
                let hash = version.as_ref().map(|version| version.frontiers_hash);
                if let Some(version) = version {
                    let previous = if self.demo_history_limits {
                        sqlx::query_scalar::<_, String>(
                            "SELECT id FROM (SELECT id, frontiers FROM doc_versions
                             WHERE doc_id = $1 AND created_by = $2 AND kind = 'approval'
                             ORDER BY version_num DESC LIMIT 1) AS latest WHERE frontiers = $3",
                        )
                        .bind(doc_id.to_string())
                        .bind(actor_id.to_string())
                        .bind(&version.frontiers)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(history_error("find matching reviewer version"))?
                    } else {
                        None
                    };
                    if let Some(id) = previous {
                        audit.metadata["versionId"] = serde_json::json!(id);
                        version_id = Some(id);
                    } else {
                        Self::insert_version(&mut tx, doc_id, *version, false).await?;
                    }
                }
                let updated = sqlx::query(
                    "UPDATE doc_approvals SET status = ?1, version_id = ?2, frontiers_hash = ?3,
                            note = ?4, decided_by_token_id = ?7,
                            decided_by_agent_name = (SELECT t.name || ' · via ' || u.display_name FROM api_tokens t JOIN users u ON u.id = t.user_id WHERE t.id = ?7),
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     WHERE doc_id = ?5 AND reviewer_id = ?6",
                )
                .bind(status)
                .bind(version_id)
                .bind(hash.as_ref().map(|hash| hash.as_slice()))
                .bind(note)
                .bind(doc_id.to_string())
                .bind(actor_id.to_string())
                .bind(audit.actor_token_id.map(|id| id.to_string()))
                .execute(&mut *tx)
                .await
                .map_err(history_error("submit approval"))?;
                if updated.rows_affected() == 0 {
                    return Err(ServerError::Forbidden {
                        code: "REVIEW_NOT_REQUESTED",
                        message: "you were not nominated to review this document".into(),
                    });
                }
            }
        }
        let rows = Self::reviewer_attestations_with(&mut *tx, doc_id).await?;
        let state = document.evaluate(rows)?;
        sqlx::query("UPDATE docs SET review_status = ?1 WHERE id = ?2")
            .bind(state.status.as_str())
            .bind(doc_id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(history_error("set document review status"))?;
        Self::insert_audit_log_with(&mut *tx, audit).await?;
        tx.commit()
            .await
            .map_err(history_error("commit approval mutation"))?;
        Ok(state)
    }
}
