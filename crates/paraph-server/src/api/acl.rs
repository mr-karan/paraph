use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use paraph_core::Role;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Duration as TimeDuration, OffsetDateTime};
use uuid::Uuid;

use crate::api::{
    error_response, load_doc_and_authorize, record_audit, require_authenticated_user,
    server_error_to_response, ApiEnvelope, AppState,
};
use crate::auth::tokens::{generate_share_link_token, hash_password_async, sha256_bytes};
use crate::auth::RequestContext;
use crate::error::ServerError;
use crate::store::{
    parse_db_role, parse_rfc3339_utc, parse_share_link_role, role_to_db_str, AuditLogEntry,
    AuditLogPage, AuditLogQuery, CreateShareLinkInput, ShareLinkRecord, DEFAULT_AUDIT_LIMIT,
    DEFAULT_OWNER_ID, MAX_USER_SEARCH_LIMIT,
};

#[derive(Debug, Deserialize)]
pub struct SearchUsersParams {
    pub q: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMemberRequest {
    pub user_id: Option<Uuid>,
    pub email: Option<String>,
    pub role: String,
    #[serde(default)]
    pub if_missing: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMemberRoleRequest {
    pub role: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateShareLinkRequest {
    #[serde(default)]
    pub label: String,
    pub role: String,
    #[serde(default)]
    pub require_login: bool,
    pub password: Option<String>,
    pub expires_at: Option<String>,
    pub expires_in_secs: Option<i64>,
    pub max_uses: Option<i32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedShareLinkResponse {
    pub link: ShareLinkRecord,
    pub raw_token: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct DocAuditLogsParams {
    pub action: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminAuditLogsParams {
    pub doc_id: Option<String>,
    pub action: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub format: Option<String>,
}

pub async fn search_users_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    query_res: Result<Query<SearchUsersParams>, QueryRejection>,
) -> Response {
    let Query(params) = match query_res {
        Ok(q) => q,
        Err(rejection) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            );
        }
    };

    if let Err(err) = require_authenticated_user(&ctx, &state.config, &state.store).await {
        return server_error_to_response(err);
    }

    let limit = params
        .limit
        .unwrap_or(MAX_USER_SEARCH_LIMIT)
        .min(MAX_USER_SEARCH_LIMIT);
    match state
        .store
        .search_users(params.q.as_deref().unwrap_or(""), limit)
        .await
    {
        Ok(items) => (
            StatusCode::OK,
            Json(ApiEnvelope {
                data: json!({ "items": items }),
            }),
        )
            .into_response(),
        Err(err) => server_error_to_response(err),
    }
}

// ---- Document Members ----

pub async fn list_doc_members_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::View).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    // Anonymous capability-link guests and authenticated non-members (link-only) must not
    // enumerate document member identities or email addresses.
    if !access.dev_open_access {
        let is_explicit_member = match &ctx.session_user {
            Some(user) if doc.owner_id == user.id => true,
            Some(user) => match state.store.get_doc_member_role(doc.id, user.id).await {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(err) => return server_error_to_response(err),
            },
            None => false,
        };
        if !is_explicit_member {
            return error_response(
                StatusCode::FORBIDDEN,
                "FORBIDDEN",
                "only authenticated document members can view the member list",
            );
        }
    }

    match state.store.list_doc_members(doc.id).await {
        Ok(items) => (
            StatusCode::OK,
            Json(ApiEnvelope {
                data: json!({ "items": items }),
            }),
        )
            .into_response(),
        Err(err) => server_error_to_response(err),
    }
}

pub async fn upsert_doc_member_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
    payload_res: Result<Json<UpsertMemberRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return error_response(rejection.status(), "INVALID_JSON", rejection.body_text());
        }
    };

    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }

    let role = match parse_db_role(&body.role) {
        Ok(r) => r,
        Err(err) => return server_error_to_response(err),
    };

    let target_user_id = if let Some(uid) = body.user_id {
        uid
    } else if let Some(email) = body
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match state.store.get_user_with_password_by_email(email).await {
            Ok(Some((u, _))) => u.id,
            Ok(None) => {
                return error_response(
                    StatusCode::NOT_FOUND,
                    "USER_NOT_FOUND",
                    format!("no user found with email '{email}'"),
                );
            }
            Err(err) => return server_error_to_response(err),
        }
    } else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_INPUT",
            "either 'userId' or 'email' must be provided",
        );
    };

    let actor_uid = access
        .user
        .as_ref()
        .map(|u| u.id)
        .unwrap_or(DEFAULT_OWNER_ID);

    match state
        .store
        .write_doc_member(doc.id, target_user_id, role, actor_uid, body.if_missing)
        .await
    {
        Ok((member, changed)) => {
            if changed {
                state.room_hub.notify_acl_change(doc.id).await;
                record_audit(
                    &state.store,
                    Some(actor_uid),
                    None,
                    None,
                    ctx.ip_addr,
                    ctx.user_agent,
                    Some(doc.id),
                    "acl.member_upsert",
                    json!({
                        "targetUserId": target_user_id,
                        "role": member.role,
                    }),
                )
                .await;
            }
            (StatusCode::CREATED, Json(ApiEnvelope { data: member })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

pub async fn update_doc_member_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path((id_raw, user_id_raw)): Path<(String, String)>,
    headers: HeaderMap,
    payload_res: Result<Json<UpdateMemberRoleRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return error_response(rejection.status(), "INVALID_JSON", rejection.body_text());
        }
    };

    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };
    let Ok(target_user_id) = Uuid::parse_str(&user_id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_USER_ID",
            format!("expected UUID user id, got '{user_id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }

    let role = match parse_db_role(&body.role) {
        Ok(r) => r,
        Err(err) => return server_error_to_response(err),
    };

    match state
        .store
        .update_doc_member_role(doc.id, target_user_id, role)
        .await
    {
        Ok(member) => {
            state.room_hub.notify_acl_change(doc.id).await;
            record_audit(
                &state.store,
                access.user.as_ref().map(|u| u.id),
                None,
                None,
                ctx.ip_addr,
                ctx.user_agent,
                Some(doc.id),
                "acl.member_role_updated",
                json!({
                    "targetUserId": target_user_id,
                    "role": role_to_db_str(role),
                }),
            )
            .await;
            (StatusCode::OK, Json(ApiEnvelope { data: member })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

pub async fn remove_doc_member_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path((id_raw, user_id_raw)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };
    let Ok(target_user_id) = Uuid::parse_str(&user_id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_USER_ID",
            format!("expected UUID user id, got '{user_id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }

    match state.store.remove_doc_member(doc.id, target_user_id).await {
        Ok(true) => {
            state.room_hub.notify_acl_change(doc.id).await;
            record_audit(
                &state.store,
                access.user.as_ref().map(|u| u.id),
                None,
                None,
                ctx.ip_addr,
                ctx.user_agent,
                Some(doc.id),
                "acl.member_removed",
                json!({ "targetUserId": target_user_id }),
            )
            .await;
            (
                StatusCode::OK,
                Json(ApiEnvelope {
                    data: json!({ "removed": true, "userId": target_user_id }),
                }),
            )
                .into_response()
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "MEMBER_NOT_FOUND",
            format!("user '{target_user_id}' is not a member of document '{doc_id}'"),
        ),
        Err(err) => server_error_to_response(err),
    }
}

// ---- Share Links ----

pub async fn list_share_links_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (doc, _access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    match state.store.list_share_links(doc.id).await {
        Ok(items) => (
            StatusCode::OK,
            Json(ApiEnvelope {
                data: json!({ "items": items }),
            }),
        )
            .into_response(),
        Err(err) => server_error_to_response(err),
    }
}

pub async fn create_share_link_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
    payload_res: Result<Json<CreateShareLinkRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return error_response(rejection.status(), "INVALID_JSON", rejection.body_text());
        }
    };

    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }

    let role = match parse_share_link_role(&body.role) {
        Ok(r) => r,
        Err(err) => return server_error_to_response(err),
    };

    if body.require_login && state.oidc.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "OIDC_NOT_CONFIGURED",
            "requireLogin share links require OIDC to be configured",
        );
    }

    let label = body.label.trim().to_owned();
    if label.chars().count() > 120 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_LABEL",
            "share link label must be at most 120 characters",
        );
    }

    if let Some(max_uses) = body.max_uses {
        if max_uses <= 0 {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_MAX_USES",
                "maxUses must be a positive integer",
            );
        }
    }

    let expires_at = if let Some(raw_ts) = body.expires_at.as_deref() {
        match parse_rfc3339_utc(raw_ts) {
            Ok(dt) => Some(dt),
            Err(err) => return server_error_to_response(err),
        }
    } else if let Some(secs) = body.expires_in_secs {
        if secs <= 0 {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_EXPIRY",
                "expiresInSecs must be positive",
            );
        }
        Some(OffsetDateTime::now_utc() + TimeDuration::seconds(secs))
    } else {
        None
    };

    let password_hash = match body.password {
        Some(pw) if !pw.is_empty() => match hash_password_async(pw).await {
            Ok(h) => Some(h),
            Err(err) => return server_error_to_response(err),
        },
        _ => None,
    };

    let raw_token = generate_share_link_token();
    let token_hash = sha256_bytes(&raw_token);
    let created_by = access
        .user
        .as_ref()
        .map(|u| u.id)
        .unwrap_or(DEFAULT_OWNER_ID);

    let record = match state
        .store
        .create_share_link(CreateShareLinkInput {
            doc_id: doc.id,
            label,
            token_hash,
            role,
            require_login: body.require_login,
            password_hash,
            expires_at,
            max_uses: body.max_uses,
            created_by,
        })
        .await
    {
        Ok(r) => r,
        Err(err) => return server_error_to_response(err),
    };

    let url = format!(
        "{}/s/{raw_token}",
        state.config.app.public_url.trim().trim_end_matches('/')
    );

    record_audit(
        &state.store,
        Some(created_by),
        Some(record.id),
        None,
        ctx.ip_addr,
        ctx.user_agent,
        Some(doc.id),
        "share_link.create",
        json!({
            "label": record.label,
            "role": role_to_db_str(record.role),
            "requireLogin": record.require_login,
            "hasPassword": record.has_password,
            "maxUses": record.max_uses,
            "expiresAt": record.expires_at,
        }),
    )
    .await;

    let mut res = (
        StatusCode::CREATED,
        Json(ApiEnvelope {
            data: CreatedShareLinkResponse {
                link: record,
                raw_token,
                url,
            },
        }),
    )
        .into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub async fn revoke_share_link_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path((id_raw, link_id_raw)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };
    let Ok(link_id) = Uuid::parse_str(&link_id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_LINK_ID",
            format!("expected UUID share link id, got '{link_id_raw}'"),
        );
    };

    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }

    match state.store.revoke_share_link(doc.id, link_id).await {
        Ok(true) => {
            state.room_hub.notify_acl_change(doc.id).await;
            record_audit(
                &state.store,
                access.user.as_ref().map(|u| u.id),
                Some(link_id),
                None,
                ctx.ip_addr,
                ctx.user_agent,
                Some(doc.id),
                "share_link.revoke",
                json!({ "linkId": link_id }),
            )
            .await;
            (
                StatusCode::OK,
                Json(ApiEnvelope {
                    data: json!({ "revoked": true, "linkId": link_id }),
                }),
            )
                .into_response()
        }
        Ok(false) => error_response(
            StatusCode::NOT_FOUND,
            "SHARE_LINK_NOT_FOUND",
            format!("share link '{link_id}' was not found on document '{doc_id}'"),
        ),
        Err(err) => server_error_to_response(err),
    }
}

// ---- Audit Logs (Per-Doc Owner & Instance Admin) ----

pub async fn doc_audit_logs_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
    query_res: Result<Query<DocAuditLogsParams>, QueryRejection>,
) -> Response {
    let Query(params) = match query_res {
        Ok(q) => q,
        Err(rejection) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            );
        }
    };

    let Ok(doc_id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (doc, _access) =
        match load_doc_and_authorize(&state, &headers, &ctx, doc_id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    let query = AuditLogQuery {
        doc_id: Some(doc.id),
        action: params.action,
        limit: params.limit.unwrap_or(DEFAULT_AUDIT_LIMIT),
        offset: params.offset.unwrap_or(0),
    };

    match state.store.list_audit_logs(&query).await {
        Ok(page) => format_audit_log_response(page, params.format.as_deref()),
        Err(err) => server_error_to_response(err),
    }
}

pub async fn admin_audit_logs_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    query_res: Result<Query<AdminAuditLogsParams>, QueryRejection>,
) -> Response {
    let Query(params) = match query_res {
        Ok(q) => q,
        Err(rejection) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            );
        }
    };

    let user = match require_authenticated_user(&ctx, &state.config, &state.store).await {
        Ok(u) => u,
        Err(err) => return server_error_to_response(err),
    };

    if !user.is_instance_admin {
        return error_response(
            StatusCode::FORBIDDEN,
            "ADMIN_REQUIRED",
            "instance administrator access is required to view global audit logs",
        );
    }

    let doc_id = match params
        .doc_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match Uuid::parse_str(raw) {
            Ok(id) => Some(id),
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_DOC_ID",
                    format!("expected UUID doc_id filter, got '{raw}'"),
                );
            }
        },
        None => None,
    };

    let query = AuditLogQuery {
        doc_id,
        action: params.action,
        limit: params.limit.unwrap_or(DEFAULT_AUDIT_LIMIT),
        offset: params.offset.unwrap_or(0),
    };

    match state.store.list_audit_logs(&query).await {
        Ok(page) => format_audit_log_response(page, params.format.as_deref()),
        Err(err) => server_error_to_response(err),
    }
}

fn format_audit_log_response(page: AuditLogPage, format: Option<&str>) -> Response {
    match format
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("json") => (StatusCode::OK, Json(ApiEnvelope { data: page })).into_response(),
        Some("jsonl") => {
            let mut out = String::new();
            for item in &page.items {
                if let Ok(line) = serde_json::to_string(item) {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"audit-logs.jsonl\""),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
                out,
            )
                .into_response()
        }
        Some("csv") => {
            let mut out = String::from(
                "id,occurred_at,actor_user_id,actor_email,actor_display_name,actor_link_id,actor_anon_id,ip_addr,user_agent,doc_id,action,metadata\r\n",
            );
            for item in &page.items {
                append_audit_csv_row(&mut out, item);
            }
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/csv; charset=utf-8"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"audit-logs.csv\""),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
                out,
            )
                .into_response()
        }
        Some(other) => error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_FORMAT",
            format!("unsupported audit log format '{other}'; expected json, jsonl, or csv"),
        ),
    }
}

fn append_audit_csv_row(out: &mut String, item: &AuditLogEntry) {
    let meta_json = serde_json::to_string(&item.metadata).unwrap_or_else(|_| "{}".to_owned());
    let actor_user = item.actor_user_id.map(|u| u.to_string());
    let actor_link = item.actor_link_id.map(|u| u.to_string());
    let doc_id = item.doc_id.map(|u| u.to_string());

    let id_str = item.id.to_string();
    let cols: [(&str, bool); 12] = [
        (&id_str, false),
        (&item.occurred_at, true),
        (actor_user.as_deref().unwrap_or(""), true),
        (item.actor_email.as_deref().unwrap_or(""), true),
        (item.actor_display_name.as_deref().unwrap_or(""), true),
        (actor_link.as_deref().unwrap_or(""), true),
        (item.actor_anon_id.as_deref().unwrap_or(""), true),
        (item.ip_addr.as_deref().unwrap_or(""), true),
        (item.user_agent.as_deref().unwrap_or(""), true),
        (doc_id.as_deref().unwrap_or(""), true),
        (&item.action, true),
        (&meta_json, true),
    ];
    for (idx, (col, neutralize)) in cols.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_csv_field(out, col, *neutralize);
    }
    out.push_str("\r\n");
}

fn needs_csv_formula_neutralization(field: &str) -> bool {
    let trimmed = field.trim_start_matches(' ');
    matches!(
        trimmed.chars().next(),
        Some('=' | '+' | '-' | '@' | '\t' | '\r')
    )
}

fn push_csv_field(out: &mut String, field: &str, neutralize_formula: bool) {
    let owned;
    let effective = if neutralize_formula && needs_csv_formula_neutralization(field) {
        owned = format!("'{field}");
        owned.as_str()
    } else {
        field
    };

    if effective.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in effective.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(effective);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_field_neutralizes_formula_injection_prefixes() {
        for (input, expected) in [
            ("normal text", "normal text"),
            ("=SUM(A1:A2)", "'=SUM(A1:A2)"),
            ("+cmd|' /C calc'!A0", "'+cmd|' /C calc'!A0"),
            ("-2+3", "'-2+3"),
            ("@SUM(1+1)", "'@SUM(1+1)"),
            ("  \ttext", "'  \ttext"),
            ("  \rtext", "\"'  \rtext\""),
            ("\t=1+1", "'\t=1+1"),
            ("\r=1+1", "\"'\r=1+1\""),
            (
                "   =HYPERLINK(\"http://x\",\"y\")",
                "\"'   =HYPERLINK(\"\"http://x\"\",\"\"y\"\")\"",
            ),
            ("  +1", "'  +1"),
        ] {
            let mut out = String::new();
            push_csv_field(&mut out, input, true);
            assert_eq!(out, expected, "input={input:?}");
        }

        // Numeric column does not get prefixed.
        let mut num_out = String::new();
        push_csv_field(&mut num_out, "-42", false);
        assert_eq!(num_out, "-42");
    }
}
