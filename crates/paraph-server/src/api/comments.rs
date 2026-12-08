use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use paraph_core::Role;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{error_response, load_doc_and_authorize, record_audit, server_error_to_response};
use super::{load_doc_and_authorize_with_mode, ApiEnvelope, AppState};
use crate::auth::{DocAccessMode, RequestContext};
use crate::error::ServerError;
use crate::rooms::protocol::DocEvent;
use crate::store::comments::{
    AnchorAuditContext, CommentActor, CommentAnchor, CommentAnchorUpdate, CommentBody, CommentData,
    CommentMutation, CommentStatus, NewComment,
};
use crate::store::MAX_SEARCH_QUERY_CHARS;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/docs/{id}/comments", get(list).post(create))
        .route(
            "/api/v1/docs/{id}/comments/{comment_id}/messages",
            post(reply),
        )
        .route(
            "/api/v1/docs/{id}/comments/{comment_id}/messages/{message_id}",
            patch(edit).delete(delete_message),
        )
        .route(
            "/api/v1/docs/{id}/comments/{comment_id}/resolve",
            post(resolve),
        )
        .route(
            "/api/v1/docs/{id}/comments/{comment_id}/reopen",
            post(reopen),
        )
        .route(
            "/api/v1/docs/{id}/comments/{comment_id}/anchor",
            patch(refresh_anchor),
        )
        .route("/api/v1/docs/{id}/mentions", get(mentions))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
struct MentionsQuery {
    q: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequest {
    body_md: String,
    start_cursor: Option<String>,
    end_cursor: Option<String>,
    start_container_id: Option<String>,
    end_container_id: Option<String>,
    suggestion_id: Option<String>,
    #[serde(default)]
    quoted_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageRequest {
    body_md: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshAnchorRequest {
    start_cursor: Option<String>,
    end_cursor: Option<String>,
    start_container_id: Option<String>,
    end_container_id: Option<String>,
    #[serde(default)]
    anchor_orphaned: bool,
}

enum CommentError {
    Server(ServerError),
    InvalidJson(StatusCode),
}

impl From<ServerError> for CommentError {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

impl IntoResponse for CommentError {
    fn into_response(self) -> Response {
        match self {
            Self::Server(error) => server_error_to_response(error),
            Self::InvalidJson(status) => {
                error_response(status, "INVALID_JSON", "invalid comment request body")
            }
        }
    }
}

fn invalid_input(code: &'static str, message: &str) -> CommentError {
    ServerError::InvalidInput {
        code,
        message: message.into(),
    }
    .into()
}

fn path<T>(input: Result<Path<T>, PathRejection>) -> Result<T, CommentError> {
    input
        .map(|Path(value)| value)
        .map_err(|_| invalid_input("INVALID_PATH", "expected UUIDs in the request path"))
}

fn query<T>(input: Result<Query<T>, QueryRejection>) -> Result<T, CommentError> {
    input
        .map(|Query(value)| value)
        .map_err(|_| invalid_input("INVALID_QUERY", "invalid query parameters"))
}

fn payload<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, CommentError> {
    input
        .map(|Json(value)| value)
        .map_err(|err| CommentError::InvalidJson(err.status()))
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<ListQuery>, QueryRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let doc_id = path(ids)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let params = query(params)?;
    let status = match params.status.as_deref() {
        None | Some("all") => None,
        Some(value) => Some(CommentStatus::parse(value)?),
    };
    let data = state.store.list_comments(doc_id, status).await?;
    Ok(Json(ApiEnvelope { data }))
}

async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<Uuid>, PathRejection>,
    input: Result<Json<CreateRequest>, JsonRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let doc_id = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        let body = payload(input)?;
        if body.quoted_text.len() > 4 * 1024 || body.quoted_text.contains('\0') {
            return Err(invalid_input(
                "INVALID_QUOTED_TEXT",
                "quotedText must fit within 4 KiB",
            ));
        }
        if body
            .suggestion_id
            .as_ref()
            .is_some_and(|id| id.len() > 512 || id.contains('\0'))
        {
            return Err(invalid_input(
                "INVALID_SUGGESTION_ID",
                "suggestionId must fit within 512 bytes",
            ));
        }
        Ok(CommentMutation::Create(Box::new(NewComment {
            suggestion_id: body.suggestion_id,
            start: CommentAnchor::parse(body.start_cursor, body.start_container_id)?,
            end: CommentAnchor::parse(body.end_cursor, body.end_container_id)?,
            quoted_text: body.quoted_text,
            body: CommentBody::parse(body.body_md)?,
        })))
    })
    .await
}

async fn reply(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    input: Result<Json<MessageRequest>, JsonRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id) = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        let body = CommentBody::parse(payload(input)?.body_md)?;
        Ok(CommentMutation::Reply { comment_id, body })
    })
    .await
}

async fn edit(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid, Uuid)>, PathRejection>,
    input: Result<Json<MessageRequest>, JsonRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id, message_id) = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        let body = CommentBody::parse(payload(input)?.body_md)?;
        Ok(CommentMutation::Edit {
            comment_id,
            message_id,
            body,
        })
    })
    .await
}

async fn delete_message(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid, Uuid)>, PathRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id, message_id) = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        Ok(CommentMutation::Delete {
            comment_id,
            message_id,
        })
    })
    .await
}

async fn resolve(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id) = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        Ok(CommentMutation::SetStatus {
            comment_id,
            status: CommentStatus::Resolved,
        })
    })
    .await
}

async fn reopen(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id) = path(ids)?;
    mutate(state, ctx, headers, doc_id, Role::Comment, || {
        Ok(CommentMutation::SetStatus {
            comment_id,
            status: CommentStatus::Open,
        })
    })
    .await
}

async fn refresh_anchor(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    input: Result<Json<RefreshAnchorRequest>, JsonRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let (doc_id, comment_id) = path(ids)?;
    let audit = AnchorAuditContext {
        ip_addr: ctx.ip_addr.clone(),
        user_agent: ctx.user_agent.clone(),
    };
    mutate(state, ctx, headers, doc_id, Role::Edit, || {
        let body = payload(input)?;
        let update = if body.anchor_orphaned {
            CommentAnchorUpdate::Orphaned
        } else {
            if body.start_cursor.is_none() || body.end_cursor.is_none() {
                return Err(invalid_input(
                    "INVALID_COMMENT_CURSOR",
                    "restoring an anchor requires both cursors",
                ));
            }
            CommentAnchorUpdate::Restored {
                start: CommentAnchor::parse(body.start_cursor, body.start_container_id)?,
                end: CommentAnchor::parse(body.end_cursor, body.end_container_id)?,
            }
        };
        Ok(CommentMutation::RefreshAnchor {
            comment_id,
            update,
            audit,
        })
    })
    .await
}

async fn mentions(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<MentionsQuery>, QueryRejection>,
) -> Result<impl IntoResponse, CommentError> {
    let doc_id = path(ids)?;
    let (doc, access) =
        load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Comment).await?;
    if doc.trashed_at.is_some() {
        return Err(ServerError::DocTrashed(doc_id.to_string()).into());
    }
    let params = query(params)?;
    let q = params.q.as_deref().unwrap_or_default().trim();
    if q.chars().count() > MAX_SEARCH_QUERY_CHARS || q.contains('\0') {
        return Err(invalid_input(
            "INVALID_QUERY",
            "mention search must fit within 256 characters",
        ));
    }
    let data = state
        .store
        .mention_targets(
            doc_id,
            q,
            access.user.is_some() && ctx.session_user.is_some(),
        )
        .await?;
    let teams = state
        .store
        .mention_teams(doc_id, q, ctx.session_user.is_some())
        .await?;
    Ok(Json(ApiEnvelope {
        data: serde_json::json!({"items":data,"teams":teams}),
    }))
}

async fn mutate(
    state: AppState,
    ctx: RequestContext,
    headers: HeaderMap,
    doc_id: Uuid,
    min_role: Role,
    input: impl FnOnce() -> Result<CommentMutation, CommentError>,
) -> Result<(StatusCode, Json<ApiEnvelope<CommentData>>), CommentError> {
    let (doc, access) = load_doc_and_authorize_with_mode(
        &state,
        &headers,
        &ctx,
        doc_id,
        min_role,
        DocAccessMode::CommentMutation,
    )
    .await?;
    if doc.trashed_at.is_some() {
        return Err(ServerError::DocTrashed(doc_id.to_string()).into());
    }
    let actor = CommentActor {
        token_id: ctx.token_id(),
        user_id: access.user.as_ref().map(|user| user.id),
        link_id: access.link_id,
        anon_id: access.anon_id.as_deref(),
        display_name: &access.display_name,
        can_moderate: access.role == Role::Owner
            || access.user.as_ref().is_some_and(|user| {
                user.is_instance_admin && ctx.api_token.as_ref().is_none_or(|t| t.allow_admin)
            }),
    };
    let mutation = input()?;
    let (action, status, transition) = match &mutation {
        CommentMutation::Create(_) => (Some("comment.create"), StatusCode::CREATED, None),
        CommentMutation::Reply { .. } => (Some("comment.reply"), StatusCode::CREATED, None),
        CommentMutation::Edit { .. } => (Some("comment.edit"), StatusCode::OK, None),
        CommentMutation::Delete { .. } => (Some("comment.delete"), StatusCode::OK, None),
        CommentMutation::RefreshAnchor { .. } => (None, StatusCode::OK, None),
        CommentMutation::SetStatus {
            status: CommentStatus::Resolved,
            ..
        } => (
            Some("comment.resolve"),
            StatusCode::OK,
            Some(CommentStatus::Resolved),
        ),
        CommentMutation::SetStatus {
            status: CommentStatus::Open,
            ..
        } => (
            Some("comment.reopen"),
            StatusCode::OK,
            Some(CommentStatus::Open),
        ),
    };
    let changed = state.store.mutate_comment(doc_id, &actor, mutation).await?;
    let data = CommentData {
        comment: changed.comment,
    };
    if changed.changed {
        if matches!(action, Some("comment.create" | "comment.reply")) {
            use crate::store::notifications::{Kind, Notice};
            if let Some(message) = data.comment.messages.last() {
                let mentions: std::collections::BTreeSet<_> =
                    message.mentions.iter().copied().take(200).collect();
                let notice = |kind| Notice {
                    doc: &doc,
                    actor: actor.user_id,
                    actor_name: actor.display_name,
                    actor_token_id: actor.token_id,
                    kind,
                    target: data.comment.id.to_string(),
                    excerpt: &message.body_md,
                };
                if !mentions.is_empty() {
                    state.publish(notice(Kind::Mention), mentions.clone()).await;
                }
                if action == Some("comment.reply") {
                    let participants = data
                        .comment
                        .messages
                        .iter()
                        .filter_map(|m| m.author_user_id)
                        .chain(data.comment.created_by_user_id)
                        .filter(|id| !mentions.contains(id))
                        .collect();
                    state
                        .publish(notice(Kind::CommentReply), participants)
                        .await;
                }
            }
        }
        let event = match transition {
            None => DocEvent::CommentUpserted(&data),
            Some(CommentStatus::Resolved) => DocEvent::CommentResolved(&data),
            Some(CommentStatus::Open) => DocEvent::CommentReopened(&data),
        };
        state.room_hub.broadcast_doc_event(doc_id, event).await;
        if let Some(action) = action {
            record_audit(
                &state.store,
                &ctx,
                actor.user_id,
                actor.link_id,
                access.anon_id,
                Some(doc_id),
                action,
                json!({ "commentId": data.comment.id }),
            )
            .await;
        }
    }
    Ok((status, Json(ApiEnvelope { data })))
}
