use loro::LoroDoc;
use paraph_core::{
    check_approval_staleness, compute_frontiers_attestation_hash, ApprovalFreshness,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::versions::{decompress, NewVersion};
use super::{DbStore, NewAuditLog, ReviewStatus};
use crate::error::ServerError;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewDecision {
    Approved,
    ChangesRequested,
}

pub(crate) enum ApprovalWrite {
    Request {
        reviewer_ids: Vec<Uuid>,
    },
    Submit {
        decision: ReviewDecision,
        note: Option<String>,
        version: Option<Box<NewVersion>>,
    },
}

#[derive(Serialize)]
pub(super) struct Nomination {
    id: Uuid,
    reviewer_id: Uuid,
}

impl Nomination {
    pub(super) fn new(reviewer_id: Uuid) -> Self {
        Self {
            id: Uuid::now_v7(),
            reviewer_id,
        }
    }
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reviewer {
    id: String,
    pub(crate) reviewer_id: String,
    reviewer_name: String,
    decided_by_token_id: Option<String>,
    color_index: i16,
    pub(crate) requested_by: String,
    status: String,
    version_id: Option<String>,
    note: Option<String>,
    requested_at: String,
    decided_at: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ReviewerAttestation {
    #[sqlx(flatten)]
    reviewer: Reviewer,
    version_num: Option<i32>,
    frontiers: Option<Vec<u8>>,
    frontiers_hash: Option<Vec<u8>>,
    pm_json_zstd: Option<Vec<u8>>,
}

pub(crate) struct ReviewDocument<'a> {
    pub(crate) doc: &'a LoroDoc,
    pub(crate) max_doc_bytes: usize,
    pub(crate) open_suggestions: i32,
    pub(crate) previous_status: ReviewStatus,
}

pub(crate) struct ApprovalState {
    pub(crate) report: ApprovalReport,
    pub(crate) status: ReviewStatus,
    pub(crate) compare_version: Option<Uuid>,
}

impl ReviewDocument<'_> {
    pub(super) fn evaluate(
        &self,
        rows: Vec<ReviewerAttestation>,
    ) -> Result<ApprovalState, ServerError> {
        let mut approved: Vec<_> = rows
            .iter()
            .filter(|row| row.reviewer.status == "approved")
            .collect();
        approved.sort_unstable_by_key(|row| row.version_num);
        let mut freshness = None;
        let mut compare_version = None;
        for row in approved {
            let id = row
                .reviewer
                .version_id
                .as_deref()
                .and_then(|id| Uuid::parse_str(id).ok());
            let (Some(id), Some(pm_json_zstd), Some(frontiers), Some(hash)) = (
                id,
                row.pm_json_zstd.as_deref(),
                row.frontiers.as_deref(),
                row.frontiers_hash.as_deref(),
            ) else {
                return Err(ServerError::Storage(
                    "approved reviewer has no valid version attestation".into(),
                ));
            };
            let pm_json = decompress(pm_json_zstd, self.max_doc_bytes)?;
            if compute_frontiers_attestation_hash(frontiers, &pm_json) != hash {
                return Err(ServerError::Storage(
                    "approval snapshot failed attestation verification".into(),
                ));
            }
            let result = check_approval_staleness(&pm_json, self.doc)?;
            if !matches!(freshness, Some(ApprovalFreshness::Outdated { .. })) {
                compare_version = Some(id);
                freshness = Some(result);
            }
        }

        let status = if rows.is_empty() {
            self.previous_status
        } else if rows
            .iter()
            .any(|row| row.reviewer.status == "changes_requested")
        {
            ReviewStatus::ChangesRequested
        } else if self.open_suggestions > 0
            || rows.iter().any(|row| row.reviewer.status == "pending")
        {
            ReviewStatus::InReview
        } else if matches!(freshness, Some(ApprovalFreshness::Outdated { .. })) {
            ReviewStatus::ApprovedOutdated
        } else {
            ReviewStatus::Approved
        };
        Ok(ApprovalState {
            report: ApprovalReport {
                frontiers_hash: paraph_core::frontiers_hash(self.doc),
                reviewers: rows
                    .into_iter()
                    .map(|row| {
                        let mut reviewer = row.reviewer;
                        if let Some(id) = &reviewer.decided_by_token_id {
                            reviewer.color_index = crate::auth::token_color_index(
                                &crate::auth::token_actor_key(&reviewer.reviewer_id, id),
                            );
                        }
                        reviewer
                    })
                    .collect(),
                review_status: status.as_str().to_owned(),
                freshness,
            },
            status,
            compare_version,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApprovalReport {
    pub(crate) frontiers_hash: String,
    pub(crate) reviewers: Vec<Reviewer>,
    pub(crate) review_status: String,
    pub(crate) freshness: Option<ApprovalFreshness>,
}

impl DbStore {
    pub(crate) async fn review_state(
        &self,
        doc_id: Uuid,
        document: &ReviewDocument<'_>,
    ) -> Result<ApprovalState, ServerError> {
        let rows = match self {
            Self::Sqlite(s) => s.reviewer_attestations(doc_id).await?,
            Self::Postgres(s) => s.reviewer_attestations(doc_id).await?,
        };
        document.evaluate(rows)
    }

    pub(crate) async fn write_approval(
        &self,
        doc_id: Uuid,
        actor_id: Uuid,
        write: ApprovalWrite,
        audit: NewAuditLog,
        document: &ReviewDocument<'_>,
    ) -> Result<ApprovalState, ServerError> {
        match self {
            Self::Sqlite(s) => {
                s.write_approval(doc_id, actor_id, write, audit, document)
                    .await
            }
            Self::Postgres(s) => {
                s.write_approval(doc_id, actor_id, write, audit, document)
                    .await
            }
        }
    }
}
