use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use paraph_core::Role;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::versions::{audit_entry, invalid, path, payload, HistoryApiError};
use super::{load_doc_and_authorize, require_authenticated_user, ApiEnvelope, AppState};
use crate::auth::RequestContext;
use crate::store::approvals::ReviewDecision;
use crate::store::notifications::{Kind, Notice};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/docs/{id}/review-request", post(request_review))
        .route("/api/v1/docs/{id}/approvals", get(list).post(submit))
        .route("/api/v1/docs/{id}/approvals/diff", get(diff))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequest {
    #[serde(default)]
    team_ids: Vec<Uuid>,
    #[serde(default)]
    reviewer_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
struct SubmitApproval {
    status: ReviewDecision,
    note: Option<String>,
}

async fn request_review(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
    input: Result<Json<ReviewRequest>, JsonRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    let (doc, access) = load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Edit).await?;
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let req = payload(input)?;
    let mut reviewer_ids = req.reviewer_ids;
    if !req.team_ids.is_empty() {
        reviewer_ids.extend(state.store.team_reviewers(doc_id, &req.team_ids).await?);
    }
    if reviewer_ids.is_empty() {
        return Err(invalid("INVALID_REVIEWERS", "select at least one reviewer"));
    }
    reviewer_ids.sort_unstable();
    reviewer_ids.dedup();
    let audit = audit_entry(
        &access,
        &ctx,
        doc_id,
        "approval.requested",
        json!({ "reviewerIds": reviewer_ids }),
    );
    let data = state
        .room_hub
        .request_review(doc_id, user.id, reviewer_ids.clone(), audit)
        .await?;
    state
        .publish(
            Notice {
                doc: &doc,
                actor: Some(user.id),
                actor_name: &access.display_name,
                actor_token_id: ctx.token_id(),
                kind: Kind::ReviewRequested,
                target: doc_id.to_string(),
                excerpt: "",
            },
            reviewer_ids.into_iter().collect(),
        )
        .await;
    Ok(Json(ApiEnvelope { data }))
}

async fn submit(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
    input: Result<Json<SubmitApproval>, JsonRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    if ctx
        .api_token
        .as_ref()
        .is_some_and(|token| !token.role_ceiling.can_edit())
    {
        return Err(crate::ServerError::Forbidden {
            code: "TOKEN_APPROVAL_REQUIRES_EDIT",
            message: "Submitting a review decision requires a token with an Edit or Owner ceiling."
                .into(),
        }
        .into());
    }
    let (doc, access) =
        load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Comment).await?;
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let decision = payload(input)?;
    if decision
        .note
        .as_ref()
        .is_some_and(|note| note.len() > 4096 || note.contains('\0'))
    {
        return Err(invalid(
            "INVALID_APPROVAL_NOTE",
            "approval note must fit within 4 KiB",
        ));
    }
    let audit = audit_entry(&access, &ctx, doc_id, "approval.submitted", json!({}));
    let data = state
        .room_hub
        .submit_review(doc_id, user.id, decision.status, decision.note, audit)
        .await?;
    if matches!(decision.status, ReviewDecision::Approved) {
        let mut users = std::collections::BTreeSet::from([doc.owner_id]);
        for reviewer in &data.reviewers {
            if reviewer.reviewer_id == user.id.to_string() {
                match reviewer.requested_by.parse() {
                    Ok(id) => {
                        users.insert(id);
                    }
                    Err(err) => {
                        tracing::warn!(%err,%doc_id,"invalid requester in approval notification")
                    }
                }
            }
        }
        state
            .publish(
                Notice {
                    doc: &doc,
                    actor: Some(user.id),
                    actor_name: &access.display_name,
                    actor_token_id: ctx.token_id(),
                    kind: Kind::DocApproved,
                    target: doc_id.to_string(),
                    excerpt: "",
                },
                users,
            )
            .await;
    }
    Ok(Json(ApiEnvelope { data }))
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let data = state.room_hub.approvals(doc_id).await?;
    Ok(Json(ApiEnvelope { data }))
}

async fn diff(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let data = state.room_hub.approval_diff(doc_id).await?;
    Ok(Json(ApiEnvelope { data }))
}
