use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use paraph_core::Role;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{
    error_response, load_doc_and_authorize, server_error_to_response, ApiEnvelope, AppState,
};
use crate::auth::{EffectiveDocAccess, RequestContext};
use crate::error::ServerError;
use crate::store::versions::{VersionAuthor, VersionContent};
use crate::store::{NewAuditLog, MAX_TITLE_CHARS};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/docs/{id}/versions", get(list).post(create))
        .route("/api/v1/docs/{id}/versions/{ver_id}", get(detail))
        .route("/api/v1/docs/{id}/versions/{ver_id}/diff", get(diff))
        .route("/api/v1/docs/{id}/versions/{ver_id}/restore", post(restore))
}

#[derive(Deserialize)]
struct ListQuery {
    before: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffQuery {
    compare_to: Option<String>,
}

#[derive(Deserialize)]
struct CreateVersion {
    label: String,
}

pub(super) enum HistoryApiError {
    Server(ServerError),
    InvalidJson(StatusCode),
}

impl From<ServerError> for HistoryApiError {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

impl IntoResponse for HistoryApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Server(error) => server_error_to_response(error),
            Self::InvalidJson(status) => {
                error_response(status, "INVALID_JSON", "invalid JSON request body")
            }
        }
    }
}

pub(super) fn invalid(code: &'static str, message: &str) -> HistoryApiError {
    ServerError::InvalidInput {
        code,
        message: message.into(),
    }
    .into()
}

pub(super) fn path<T>(result: Result<Path<T>, PathRejection>) -> Result<T, HistoryApiError> {
    result
        .map(|Path(value)| value)
        .map_err(|_| invalid("INVALID_PATH", "expected UUIDs in the request path"))
}

fn query<T>(result: Result<Query<T>, QueryRejection>) -> Result<T, HistoryApiError> {
    result
        .map(|Query(value)| value)
        .map_err(|_| invalid("INVALID_QUERY", "invalid query parameters"))
}

pub(super) fn payload<T>(result: Result<Json<T>, JsonRejection>) -> Result<T, HistoryApiError> {
    result
        .map(|Json(value)| value)
        .map_err(|err| HistoryApiError::InvalidJson(err.status()))
}

pub(super) fn audit_entry(
    access: &EffectiveDocAccess,
    ctx: &RequestContext,
    doc_id: Uuid,
    action: &str,
    metadata: Value,
) -> NewAuditLog {
    NewAuditLog {
        actor_token_id: ctx.token_id(),
        actor_user_id: access.user.as_ref().map(|user| user.id),
        actor_link_id: access.link_id,
        actor_anon_id: access.anon_id.clone(),
        ip_addr: ctx.ip_addr.clone(),
        user_agent: ctx.user_agent.clone(),
        doc_id: Some(doc_id),
        action: action.to_owned(),
        metadata,
    }
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<ListQuery>, QueryRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let data = state
        .store
        .list_versions(doc_id, query(params)?.before)
        .await?;
    Ok(Json(ApiEnvelope { data }))
}

async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    id: Result<Path<Uuid>, PathRejection>,
    input: Result<Json<CreateVersion>, JsonRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let doc_id = path(id)?;
    let (_, access) = load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Edit).await?;
    let body = payload(input)?;
    let label = body.label.trim();
    if label.is_empty() || label.chars().count() > MAX_TITLE_CHARS || label.contains('\0') {
        return Err(invalid(
            "INVALID_VERSION_LABEL",
            "version label must contain 1 to 200 characters",
        ));
    }
    let data = state
        .room_hub
        .create_version(
            doc_id,
            label.to_owned(),
            access.user.map(|user| user.id),
            ctx.token_id(),
            state.config.demo.enabled,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope { data })))
}

async fn detail(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (doc_id, version_id) = path(ids)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let data = state
        .store
        .get_version(doc_id, version_id)
        .await?
        .into_detail(state.config.server.max_doc_bytes)?;
    Ok(Json(ApiEnvelope { data }))
}

async fn diff(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    params: Result<Query<DiffQuery>, QueryRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (doc_id, version_id) = path(ids)?;
    load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await?;
    let old = state.store.get_version(doc_id, version_id).await?;
    let max_doc_bytes = state.config.server.max_doc_bytes;
    let old_pm = old.pm_json(max_doc_bytes)?;
    let data = match query(params)?.compare_to.as_deref() {
        None | Some("current") => {
            let new = state.room_hub.current_version(doc_id).await?;
            VersionContent::diff(&old_pm, &new.pm_json, &new.authors, None)?
        }
        Some(id) => {
            let id = Uuid::parse_str(id).map_err(|_| {
                invalid(
                    "INVALID_COMPARE_TO",
                    "compareTo must be current or a version UUID",
                )
            })?;
            let new = state.store.get_version(doc_id, id).await?;
            let creator = state.store.version_creator(&new).await?;
            VersionContent::diff(
                &old_pm,
                &new.pm_json(max_doc_bytes)?,
                new.authors(),
                creator.as_ref(),
            )?
        }
    };
    Ok(Json(ApiEnvelope { data }))
}

async fn restore(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (doc_id, version_id) = path(ids)?;
    let (_, access) = load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Edit).await?;
    let audit = audit_entry(&access, &ctx, doc_id, "version.restored", json!({}));
    let author = VersionAuthor {
        actor_key: access.actor_key,
        name: access.display_name,
        color_index: access.color_index,
    };
    let data = state
        .room_hub
        .restore_version(doc_id, version_id, author, audit)
        .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope { data })))
}
