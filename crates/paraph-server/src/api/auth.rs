use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use openidconnect::url::form_urlencoded;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Duration as TimeDuration, OffsetDateTime};

use crate::api::{error_response, record_audit, server_error_to_response, ApiEnvelope, AppState};
use crate::auth::cookies::get_cookie;
use crate::auth::tokens::{
    deterministic_color_index, generate_cap_grant_token, generate_random_base62,
    generate_session_token, is_valid_share_link_token, sha256_bytes, validate_safe_next_path,
    verify_dummy_password_async, verify_password_async,
};
use crate::auth::{oidc::OidcVerifiedUser, RequestContext};
use crate::error::ServerError;
use crate::store::{role_to_db_str, ShareLinkLookup, UserRecord, DEFAULT_OWNER_ID};

const MAX_LOCAL_EMAIL_BYTES: usize = 254;
const OIDC_LINK_LOGIN_PATH: &str = "/login?next=/s/resume&oidc=required";
const OIDC_STATE_COOKIE_MAX_AGE_SECS: u64 = 600;
const PENDING_LINK_COOKIE_MAX_AGE_SECS: u64 = 600;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMeResponse {
    pub authenticated: bool,
    pub user: Option<UserRecord>,
    pub oidc_display_name: Option<String>,
    pub oidc_enabled: bool,
    pub local_auth_enabled: bool,
    pub dev_open_access: bool,
    pub demo_reset_at: Option<i64>,
    pub demo_remaining_seconds: Option<i64>,
    pub demo_reset_interval: u32,
}

#[derive(Debug, Deserialize)]
pub struct OidcLoginQuery {
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OidcCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LocalLoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct UnlockShareLinkRequest {
    pub password: String,
}

fn with_no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

fn see_other(location: &str) -> Response {
    let loc = HeaderValue::from_str(location).expect("redirect Location must be valid ASCII");
    with_no_store((StatusCode::SEE_OTHER, [(header::LOCATION, loc)]).into_response())
}

fn prefers_html_redirect(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.to_ascii_lowercase().contains("text/html"))
}

fn oidc_browser_error_code(err: &ServerError) -> &'static str {
    match err {
        ServerError::Forbidden {
            code: "GROUP_NOT_ALLOWED",
            ..
        } => "group_denied",
        ServerError::Forbidden {
            code: "OIDC_EMAIL_CONFLICT",
            ..
        } => "email_conflict",
        ServerError::Unauthorized {
            code: "OIDC_EMAIL_UNVERIFIED",
            ..
        } => "email_unverified",
        ServerError::Unauthorized {
            code: "OIDC_STATE_INVALID" | "OIDC_STATE_EXPIRED" | "OIDC_STATE_MISMATCH",
            ..
        } => "invalid_state",
        _ => "oidc_failed",
    }
}

pub async fn auth_me_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
) -> Response {
    let (authenticated, user) = if let Some(u) = ctx.session_user {
        (true, Some(u))
    } else if state.config.auth.dev_open_access {
        match state.store.get_user_by_id(DEFAULT_OWNER_ID).await {
            Ok(Some(owner)) => (true, Some(owner)),
            Ok(None) => (false, None),
            Err(err) => return with_no_store(server_error_to_response(err)),
        }
    } else {
        (false, None)
    };

    let body = AuthMeResponse {
        authenticated,
        user,
        oidc_display_name: state
            .config
            .oidc
            .as_ref()
            .and_then(|c| c.display_name.clone()),
        demo_reset_at: state.demo_reset_at,
        demo_remaining_seconds: state
            .demo_reset_at
            .map(|deadline| (deadline - OffsetDateTime::now_utc().unix_timestamp()).max(0)),
        demo_reset_interval: state.config.demo.reset_interval,
        oidc_enabled: !state.config.demo.enabled && state.oidc.is_some(),
        local_auth_enabled: !state.config.demo.enabled && state.config.auth.local_admin_enabled(),
        dev_open_access: state.config.auth.dev_open_access,
    };

    with_no_store((StatusCode::OK, Json(ApiEnvelope { data: body })).into_response())
}

pub async fn oidc_login_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    query_res: Result<Query<OidcLoginQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return with_no_store(error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            ));
        }
    };

    let Some(oidc) = &state.oidc else {
        return with_no_store(error_response(
            StatusCode::NOT_FOUND,
            "OIDC_NOT_CONFIGURED",
            "OIDC authentication is not configured on this server",
        ));
    };

    let ip_key = format!("oidc_login:{}", ctx.ip_addr.as_deref().unwrap_or("unknown"));
    if !state.oidc_login_ip_limiter.check_and_record(&ip_key) {
        return with_no_store(server_error_to_response(ServerError::RateLimited {
            message: "too many OIDC sign-in requests; please wait and try again".to_owned(),
        }));
    }

    let next_path = match query.next.as_deref() {
        Some(raw) if raw.bytes().all(|byte| byte == b' ') => "/".to_owned(),
        Some(raw) => match validate_safe_next_path(raw) {
            Some(valid) => valid,
            None => {
                return with_no_store(error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REDIRECT",
                    "redirect path 'next' must be a safe relative path starting with '/'",
                ));
            }
        },
        None => "/".to_owned(),
    };

    let started = match oidc.start_login(next_path, false).await {
        Ok(started) => started,
        Err(err) => return with_no_store(server_error_to_response(err)),
    };

    let mut res = see_other(&started.authorize_url);
    res.headers_mut().append(
        header::SET_COOKIE,
        state.cookie_policy.build_set_cookie(
            state.cookie_policy.oidc_state_cookie_name(),
            &started.flow_id,
            OIDC_STATE_COOKIE_MAX_AGE_SECS,
        ),
    );
    res
}

pub async fn oidc_callback_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    query_res: Result<Query<OidcCallbackQuery>, QueryRejection>,
) -> Response {
    let clear_oidc_cookie = state
        .cookie_policy
        .build_clear_cookie(state.cookie_policy.oidc_state_cookie_name());
    let browser_nav = prefers_html_redirect(&headers);

    let attach_clear = |mut res: Response| -> Response {
        res.headers_mut()
            .append(header::SET_COOKIE, clear_oidc_cookie.clone());
        with_no_store(res)
    };

    let oidc_failure = |safe_code: &'static str, api_res: Response| -> Response {
        if browser_nav {
            attach_clear(see_other(&format!("/login?error={safe_code}")))
        } else {
            attach_clear(api_res)
        }
    };

    let Query(query) = match query_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return oidc_failure(
                "oidc_failed",
                error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_QUERY",
                    rejection.body_text(),
                ),
            );
        }
    };

    let Some(oidc) = &state.oidc else {
        return attach_clear(error_response(
            StatusCode::NOT_FOUND,
            "OIDC_NOT_CONFIGURED",
            "OIDC authentication is not configured on this server",
        ));
    };

    if let Some(callback_state) = query
        .state
        .as_deref()
        .filter(|value| oidc.is_native_callback(value))
    {
        let code = query.code.as_deref().filter(|_| query.error.is_none());
        if code.is_none() {
            let reason = if query.error.is_some() {
                "OIDC_PROVIDER_ERROR"
            } else {
                "OIDC_CODE_MISSING"
            };
            audit_mobile_oidc_failure(&state, &ctx, reason).await;
        }
        let mut params = form_urlencoded::Serializer::new(String::new());
        params.append_pair("state", callback_state);
        match code {
            Some(code) => {
                params.append_pair("code", code);
            }
            None => {
                params.append_pair("error", "oidc_provider_error");
            }
        }
        return see_other(&format!("paraph://auth/callback?{}", params.finish()));
    }

    if let Some(provider_err) = query.error {
        record_audit(
            &state.store,
            None,
            None,
            None,
            ctx.ip_addr.clone(),
            ctx.user_agent.clone(),
            None,
            "auth.login_failed",
            json!({
                "method": "oidc",
                "reason": provider_err,
                "description": query.error_description,
            }),
        )
        .await;
        return oidc_failure(
            "oidc_provider_error",
            error_response(
                StatusCode::UNAUTHORIZED,
                "OIDC_PROVIDER_ERROR",
                "OIDC provider rejected sign-in",
            ),
        );
    }

    let flow_id = get_cookie(&headers, state.cookie_policy.oidc_state_cookie_name());
    let (Some(flow_id), Some(code), Some(state_param)) = (flow_id, query.code, query.state) else {
        record_audit(
            &state.store,
            None,
            None,
            None,
            ctx.ip_addr.clone(),
            ctx.user_agent.clone(),
            None,
            "auth.login_failed",
            json!({
                "method": "oidc",
                "reason": "missing_code_state_or_cookie",
            }),
        )
        .await;
        return oidc_failure(
            "invalid_state",
            error_response(
                StatusCode::UNAUTHORIZED,
                "OIDC_STATE_INVALID",
                "missing OIDC callback code, state, or state cookie",
            ),
        );
    };

    let verified = match oidc
        .complete_callback(&flow_id, &code, &state_param, false)
        .await
    {
        Ok(v) => v,
        Err(err) => {
            let safe_code = oidc_browser_error_code(&err);
            record_audit(
                &state.store,
                None,
                None,
                None,
                ctx.ip_addr.clone(),
                ctx.user_agent.clone(),
                None,
                "auth.login_failed",
                json!({
                    "method": "oidc",
                    "reason": err.to_string(),
                }),
            )
            .await;
            return oidc_failure(safe_code, server_error_to_response(err));
        }
    };

    let result = finish_oidc_login(&state, &ctx, verified, false).await;
    match result {
        Ok(response) => attach_clear(response),
        Err(err) => oidc_failure(oidc_browser_error_code(&err), server_error_to_response(err)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileOidcCompletion {
    flow_id: String,
    code: String,
    state: String,
}

pub async fn mobile_oidc_start_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
) -> Response {
    let Some(oidc) = &state.oidc else {
        return with_no_store(error_response(
            StatusCode::NOT_FOUND,
            "OIDC_NOT_CONFIGURED",
            "OIDC authentication is not configured on this server",
        ));
    };
    let ip_key = format!("oidc_login:{}", ctx.ip_addr.as_deref().unwrap_or("unknown"));
    if !state.oidc_login_ip_limiter.check_and_record(&ip_key) {
        return with_no_store(server_error_to_response(ServerError::RateLimited {
            message: "too many OIDC sign-in requests; please wait and try again".to_owned(),
        }));
    }
    with_no_store(match oidc.start_login("/".to_owned(), true).await {
        Ok(flow) => Json(ApiEnvelope {
            data: json!({
                "flowId": flow.flow_id,
                "authorizeUrl": flow.authorize_url,
            }),
        })
        .into_response(),
        Err(err) => server_error_to_response(err),
    })
}

async fn audit_mobile_oidc_failure(state: &AppState, ctx: &RequestContext, reason: &str) {
    record_audit(
        &state.store,
        None,
        None,
        None,
        ctx.ip_addr.clone(),
        ctx.user_agent.clone(),
        None,
        "auth.login_failed",
        json!({ "method": "oidc", "client": "mobile", "reason": reason }),
    )
    .await;
}

pub async fn mobile_oidc_complete_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Json(body): Json<MobileOidcCompletion>,
) -> Response {
    let Some(oidc) = &state.oidc else {
        return with_no_store(error_response(
            StatusCode::NOT_FOUND,
            "OIDC_NOT_CONFIGURED",
            "OIDC authentication is not configured on this server",
        ));
    };
    let result = match oidc
        .complete_callback(&body.flow_id, &body.code, &body.state, true)
        .await
    {
        Ok(verified) => finish_oidc_login(&state, &ctx, verified, true).await,
        Err(err) => Err(err),
    };
    with_no_store(match result {
        Ok(response) => response,
        Err(err) => {
            let reason = match &err {
                ServerError::Unauthorized { code, .. }
                | ServerError::Forbidden { code, .. }
                | ServerError::Conflict { code, .. } => code,
                ServerError::AuthUpstream(_) => "OIDC_UPSTREAM_ERROR",
                _ => "OIDC_LOGIN_FAILED",
            };
            audit_mobile_oidc_failure(&state, &ctx, reason).await;
            server_error_to_response(err)
        }
    })
}

async fn finish_oidc_login(
    state: &AppState,
    ctx: &RequestContext,
    verified: OidcVerifiedUser,
    native: bool,
) -> Result<Response, ServerError> {
    let color_index = deterministic_color_index(&verified.email);
    let user = state
        .store
        .upsert_oidc_user(
            &verified.issuer,
            &verified.subject,
            &verified.email,
            &verified.display_name,
            verified.avatar_url.as_deref(),
            color_index,
        )
        .await?;

    if let Some(cfg) = &state.config.oidc {
        if !cfg.admin_groups.is_empty() {
            let admin = verified.groups.iter().any(|g| cfg.admin_groups.contains(g));
            if let Err(err) = state.store.set_admin(user.id, admin).await {
                if !matches!(
                    err,
                    ServerError::Conflict {
                        code: "LAST_ADMIN",
                        ..
                    }
                ) {
                    return Err(err);
                }
            }
        }
        if cfg.sync_groups_to_teams {
            match state.store.sync_oidc_teams(user.id, &verified.groups).await {
                Ok(docs) => {
                    for doc in docs {
                        state.room_hub.notify_acl_change(doc).await;
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
    let raw_session = generate_session_token();
    let token_hash = sha256_bytes(&raw_session);
    let ttl_days = state.config.auth.session_ttl_days;
    let expires_at = OffsetDateTime::now_utc() + TimeDuration::days(ttl_days as i64);

    state
        .store
        .create_session(
            &token_hash,
            user.id,
            ctx.ip_addr.as_deref(),
            ctx.user_agent.as_deref(),
            expires_at,
        )
        .await?;

    record_audit(
        &state.store,
        Some(user.id),
        None,
        None,
        ctx.ip_addr.clone(),
        ctx.user_agent.clone(),
        None,
        "auth.login",
        json!({
            "method": "oidc",
            "issuer": verified.issuer,
        }),
    )
    .await;

    let next_path = validate_safe_next_path(&verified.next_path).unwrap_or_else(|| "/".to_owned());
    let mut res = if native {
        Json(ApiEnvelope {
            data: json!({ "user": user }),
        })
        .into_response()
    } else {
        see_other(&next_path)
    };
    res.headers_mut().append(
        header::SET_COOKIE,
        state.cookie_policy.build_set_cookie(
            state.cookie_policy.session_cookie_name(),
            &raw_session,
            ttl_days * 86_400,
        ),
    );
    Ok(res)
}

pub async fn local_login_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    payload_res: Result<Json<LocalLoginRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return with_no_store(error_response(
                rejection.status(),
                "INVALID_JSON",
                rejection.body_text(),
            ));
        }
    };

    if req.email.len() > MAX_LOCAL_EMAIL_BYTES {
        return with_no_store(error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_INPUT",
            "email must be at most 254 bytes",
        ));
    }
    let email = req.email.trim().to_ascii_lowercase();
    if email.is_empty() || req.password.is_empty() {
        return with_no_store(error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_INPUT",
            "email and password are required",
        ));
    }

    let ip_rl_key = format!("ip:{}", ctx.ip_addr.as_deref().unwrap_or("unknown"));
    if !state.local_login_ip_limiter.check_and_record(&ip_rl_key)
        || !state
            .local_login_email_limiter
            .check_and_record_email(&email)
    {
        record_audit(
            &state.store,
            None,
            None,
            None,
            ctx.ip_addr,
            ctx.user_agent,
            None,
            "auth.login_failed",
            json!({
                "method": "local",
                "email": email,
                "reason": "rate_limited",
            }),
        )
        .await;
        return with_no_store(server_error_to_response(ServerError::RateLimited {
            message: "too many sign-in attempts; please wait and try again".to_owned(),
        }));
    }

    let auth = &state.config.auth;
    let active_email = auth.local_admin_enabled()
        && auth
            .local_admin_email
            .as_deref()
            .is_some_and(|configured| configured.trim().eq_ignore_ascii_case(&email));
    let credentials = if active_email {
        match state.store.get_user_with_password_by_email(&email).await {
            Ok(found) => found,
            Err(err) => return with_no_store(server_error_to_response(err)),
        }
    } else {
        None
    };
    let user = match credentials {
        Some((user, Some(hash))) if user.oidc_issuer.is_none() && user.oidc_subject.is_none() => {
            match verify_password_async(req.password, hash).await {
                Ok(true) => Some(user),
                Ok(false) => None,
                Err(err) => return with_no_store(server_error_to_response(err)),
            }
        }
        _ => {
            if let Err(err) = verify_dummy_password_async(req.password).await {
                return with_no_store(server_error_to_response(err));
            }
            None
        }
    };

    if state.config.auth.disable_local {
        return with_no_store(error_response(
            StatusCode::FORBIDDEN,
            "LOCAL_AUTH_DISABLED",
            "local authentication is disabled on this server",
        ));
    }

    let Some(user) = user else {
        record_audit(
            &state.store,
            None,
            None,
            None,
            ctx.ip_addr,
            ctx.user_agent,
            None,
            "auth.login_failed",
            json!({
                "method": "local",
                "email": email,
                "reason": "invalid_credentials",
            }),
        )
        .await;
        return with_no_store(error_response(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "invalid email or password",
        ));
    };

    login_session(&state, ctx, user, "local").await
}

pub async fn guest_login_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
) -> Response {
    if !state.config.demo.enabled {
        return error_response(StatusCode::NOT_FOUND, "NOT_FOUND", "Demo mode is disabled.");
    }
    match state.store.create_demo_guest().await {
        Ok(user) => login_session(&state, ctx, user, "guest").await,
        Err(err) => server_error_to_response(err),
    }
}

async fn login_session(
    state: &AppState,
    ctx: RequestContext,
    user: UserRecord,
    method: &str,
) -> Response {
    let raw_session = generate_session_token();
    let token_hash = sha256_bytes(&raw_session);
    let ttl_days = state.config.auth.session_ttl_days;
    let expires_at = OffsetDateTime::now_utc() + TimeDuration::days(ttl_days as i64);

    if let Err(err) = state
        .store
        .create_session(
            &token_hash,
            user.id,
            ctx.ip_addr.as_deref(),
            ctx.user_agent.as_deref(),
            expires_at,
        )
        .await
    {
        return with_no_store(server_error_to_response(err));
    }

    record_audit(
        &state.store,
        Some(user.id),
        None,
        None,
        ctx.ip_addr,
        ctx.user_agent,
        None,
        "auth.login",
        json!({
            "method": method,
        }),
    )
    .await;

    let mut res = (
        StatusCode::OK,
        Json(ApiEnvelope {
            data: json!({ "user": user }),
        }),
    )
        .into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        state.cookie_policy.build_set_cookie(
            state.cookie_policy.session_cookie_name(),
            &raw_session,
            ttl_days * 86_400,
        ),
    );
    with_no_store(res)
}

pub async fn logout_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
) -> Response {
    if let Some(token_hash) = ctx.session_token_hash {
        if let Err(err) = state.store.revoke_session(&token_hash).await {
            return with_no_store(server_error_to_response(err));
        }
        state.room_hub.notify_session_revoked(&token_hash).await;
        record_audit(
            &state.store,
            ctx.session_user.as_ref().map(|u| u.id),
            None,
            None,
            ctx.ip_addr,
            ctx.user_agent,
            None,
            "auth.logout",
            json!({}),
        )
        .await;
    }

    let mut res = (
        StatusCode::OK,
        Json(ApiEnvelope {
            data: json!({ "loggedOut": true }),
        }),
    )
        .into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        state
            .cookie_policy
            .build_clear_cookie(state.cookie_policy.session_cookie_name()),
    );
    res.headers_mut().append(
        header::SET_COOKIE,
        state
            .cookie_policy
            .build_clear_cookie(state.cookie_policy.pending_link_cookie_name()),
    );
    with_no_store(res)
}

// ---- Capability Share Link Redemption ----

fn validate_share_link_state(link: &ShareLinkLookup) -> Result<(), ServerError> {
    if link.doc_trashed {
        return Err(ServerError::DocTrashed(link.doc_id.to_string()));
    }
    if link.revoked_at.is_some() {
        return Err(ServerError::Gone {
            code: "SHARE_LINK_REVOKED",
            message: "this share link has been revoked".to_owned(),
        });
    }
    if link
        .expires_at
        .is_some_and(|exp| OffsetDateTime::now_utc() >= exp)
    {
        return Err(ServerError::Gone {
            code: "SHARE_LINK_EXPIRED",
            message: "this share link has expired".to_owned(),
        });
    }
    if link.max_uses.is_some_and(|max| link.use_count >= max) {
        return Err(ServerError::Gone {
            code: "SHARE_LINK_EXHAUSTED",
            message: "this share link has reached its maximum number of uses".to_owned(),
        });
    }
    Ok(())
}

pub async fn redeem_share_link_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(token): Path<String>,
) -> Response {
    if !is_valid_share_link_token(&token) {
        return with_no_store(error_response(
            StatusCode::NOT_FOUND,
            "SHARE_LINK_NOT_FOUND",
            "share link is invalid or does not exist",
        ));
    }

    let token_hash = sha256_bytes(&token);
    let link = match state.store.lookup_share_link_by_hash(&token_hash).await {
        Ok(Some(link)) => link,
        Ok(None) => {
            return with_no_store(error_response(
                StatusCode::NOT_FOUND,
                "SHARE_LINK_NOT_FOUND",
                "share link is invalid or does not exist",
            ));
        }
        Err(err) => return with_no_store(server_error_to_response(err)),
    };

    if let Err(err) = validate_share_link_state(&link) {
        return with_no_store(server_error_to_response(err));
    }

    if link.require_login && !ctx.has_oidc_session() {
        let mut res = see_other(OIDC_LINK_LOGIN_PATH);
        res.headers_mut().append(
            header::SET_COOKIE,
            state.cookie_policy.build_set_cookie(
                state.cookie_policy.pending_link_cookie_name(),
                &token,
                PENDING_LINK_COOKIE_MAX_AGE_SECS,
            ),
        );
        return res;
    }

    if link.password_hash.is_some() {
        let mut res = see_other("/link-password");
        res.headers_mut().append(
            header::SET_COOKIE,
            state.cookie_policy.build_set_cookie(
                state.cookie_policy.pending_link_cookie_name(),
                &token,
                PENDING_LINK_COOKIE_MAX_AGE_SECS,
            ),
        );
        return res;
    }

    finalize_share_link_redemption(&state, &link, &ctx, false).await
}

pub async fn resume_share_link_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = get_cookie(&headers, state.cookie_policy.pending_link_cookie_name()) else {
        return with_no_store(error_response(
            StatusCode::BAD_REQUEST,
            "PENDING_LINK_MISSING",
            "no pending share link cookie was found",
        ));
    };

    let clear_pending = state
        .cookie_policy
        .build_clear_cookie(state.cookie_policy.pending_link_cookie_name());

    if !is_valid_share_link_token(&token) {
        let mut res = error_response(
            StatusCode::BAD_REQUEST,
            "SHARE_LINK_INVALID",
            "pending share link token is invalid",
        );
        res.headers_mut().append(header::SET_COOKIE, clear_pending);
        return with_no_store(res);
    }

    let token_hash = sha256_bytes(&token);
    let link = match state.store.lookup_share_link_by_hash(&token_hash).await {
        Ok(Some(link)) => link,
        Ok(None) => {
            let mut res = error_response(
                StatusCode::NOT_FOUND,
                "SHARE_LINK_NOT_FOUND",
                "share link does not exist",
            );
            res.headers_mut().append(header::SET_COOKIE, clear_pending);
            return with_no_store(res);
        }
        Err(err) => return with_no_store(server_error_to_response(err)),
    };

    if let Err(err) = validate_share_link_state(&link) {
        let mut res = server_error_to_response(err);
        res.headers_mut().append(header::SET_COOKIE, clear_pending);
        return with_no_store(res);
    }

    if link.require_login && !ctx.has_oidc_session() {
        return see_other(OIDC_LINK_LOGIN_PATH);
    }

    if link.password_hash.is_some() {
        return see_other("/link-password");
    }

    finalize_share_link_redemption(&state, &link, &ctx, false).await
}

pub async fn unlock_share_link_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    payload_res: Result<Json<UnlockShareLinkRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return with_no_store(error_response(
                rejection.status(),
                "INVALID_JSON",
                rejection.body_text(),
            ));
        }
    };

    let Some(token) = get_cookie(&headers, state.cookie_policy.pending_link_cookie_name()) else {
        return with_no_store(error_response(
            StatusCode::BAD_REQUEST,
            "PENDING_LINK_MISSING",
            "no pending share link cookie was found; re-open the share link URL",
        ));
    };

    let clear_pending = state
        .cookie_policy
        .build_clear_cookie(state.cookie_policy.pending_link_cookie_name());

    if !is_valid_share_link_token(&token) {
        let mut res = error_response(
            StatusCode::BAD_REQUEST,
            "SHARE_LINK_INVALID",
            "pending share link token is invalid",
        );
        res.headers_mut().append(header::SET_COOKIE, clear_pending);
        return with_no_store(res);
    }

    let token_hash = sha256_bytes(&token);
    let link = match state.store.lookup_share_link_by_hash(&token_hash).await {
        Ok(Some(link)) => link,
        Ok(None) => {
            let mut res = error_response(
                StatusCode::NOT_FOUND,
                "SHARE_LINK_NOT_FOUND",
                "share link does not exist",
            );
            res.headers_mut().append(header::SET_COOKIE, clear_pending);
            return with_no_store(res);
        }
        Err(err) => return with_no_store(server_error_to_response(err)),
    };

    if let Err(err) = validate_share_link_state(&link) {
        let mut res = server_error_to_response(err);
        res.headers_mut().append(header::SET_COOKIE, clear_pending);
        return with_no_store(res);
    }

    if link.require_login && !ctx.has_oidc_session() {
        return with_no_store(error_response(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "sign in with OIDC to unlock this share link",
        ));
    }

    let ip_rl_key = format!("ip:{}", ctx.ip_addr.as_deref().unwrap_or("unknown"));
    let link_rl_key = format!("link:{}", link.id);
    if !state.link_unlock_ip_limiter.check_and_record(&ip_rl_key)
        || !state
            .link_unlock_link_limiter
            .check_and_record(&link_rl_key)
    {
        record_audit(
            &state.store,
            ctx.session_user.as_ref().map(|u| u.id),
            Some(link.id),
            None,
            ctx.ip_addr,
            ctx.user_agent,
            Some(link.doc_id),
            "share_link.unlock_failed",
            json!({ "reason": "rate_limited" }),
        )
        .await;
        return with_no_store(server_error_to_response(ServerError::RateLimited {
            message: "too many password attempts; please wait and try again".to_owned(),
        }));
    }

    if let Some(expected_hash) = link.password_hash.clone() {
        let ok = match verify_password_async(body.password, expected_hash).await {
            Ok(v) => v,
            Err(err) => return with_no_store(server_error_to_response(err)),
        };
        if !ok {
            record_audit(
                &state.store,
                ctx.session_user.as_ref().map(|u| u.id),
                Some(link.id),
                None,
                ctx.ip_addr,
                ctx.user_agent,
                Some(link.doc_id),
                "share_link.unlock_failed",
                json!({ "reason": "invalid_password" }),
            )
            .await;
            return with_no_store(error_response(
                StatusCode::FORBIDDEN,
                "INVALID_LINK_PASSWORD",
                "incorrect share link password",
            ));
        }
    }

    finalize_share_link_redemption(&state, &link, &ctx, true).await
}

async fn finalize_share_link_redemption(
    state: &AppState,
    link: &ShareLinkLookup,
    ctx: &RequestContext,
    unlocked: bool,
) -> Response {
    let clear_pending = state
        .cookie_policy
        .build_clear_cookie(state.cookie_policy.pending_link_cookie_name());

    let anon_id = generate_random_base62(16);
    let raw_grant = generate_cap_grant_token();
    let ttl_days = state.config.auth.session_ttl_days;
    let (redeemed, grant_expires_at) = match state
        .store
        .redeem_share_link_and_mint_grant(link.id, &sha256_bytes(&raw_grant), &anon_id, ttl_days)
        .await
    {
        Ok(Some(result)) => result,
        Ok(None) => {
            let mut res = error_response(
                StatusCode::GONE,
                "SHARE_LINK_UNAVAILABLE",
                "share link is no longer valid or has reached its usage limit",
            );
            res.headers_mut().append(header::SET_COOKIE, clear_pending);
            return with_no_store(res);
        }
        Err(err) => return with_no_store(server_error_to_response(err)),
    };

    let cap_max_age = (grant_expires_at - OffsetDateTime::now_utc())
        .whole_seconds()
        .max(1) as u64;

    record_audit(
        &state.store,
        ctx.session_user.as_ref().map(|u| u.id),
        Some(redeemed.id),
        if ctx.session_user.is_none() {
            Some(anon_id)
        } else {
            None
        },
        ctx.ip_addr.clone(),
        ctx.user_agent.clone(),
        Some(redeemed.doc_id),
        "share_link.redeem",
        json!({
            "role": role_to_db_str(redeemed.role),
            "unlockedWithPassword": unlocked && link.password_hash.is_some(),
        }),
    )
    .await;

    let redirect_to = format!("/d/{}", redeemed.doc_slug);
    let mut res = if unlocked {
        Json(ApiEnvelope {
            data: json!({
                "redirectTo": redirect_to,
                "docId": redeemed.doc_id,
                "slug": redeemed.doc_slug,
                "role": redeemed.role,
            }),
        })
        .into_response()
    } else {
        see_other(&redirect_to)
    };
    res.headers_mut().append(
        header::SET_COOKIE,
        state.cookie_policy.build_set_cookie(
            &state.cookie_policy.cap_cookie_name(redeemed.doc_id),
            &raw_grant,
            cap_max_age,
        ),
    );
    res.headers_mut().append(header::SET_COOKIE, clear_pending);
    with_no_store(res)
}
