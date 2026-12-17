mod acl;
mod approvals;
mod assets;
mod attachments;
mod auth;
mod comments;
mod demo;
mod export;
mod folders;
mod notifications;
mod smtp;
mod teams;
mod templates;
mod tokens;
mod versions;
mod webhooks;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use paraph_core::Role;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::cookies::CookiePolicy;
use crate::auth::oidc::OidcRuntime;
use crate::auth::rate_limit::{DemoQuota, RateLimiter};
use crate::auth::{
    extract_request_context, resolve_doc_access_with_mode, DocAccessMode, EffectiveDocAccess,
    RequestContext,
};
use crate::config::{Config, IpCidr};
use crate::error::ServerError;
use crate::rooms::protocol::{DocEvent, InitialSync, MSG_EPHEMERAL, MSG_SYNC, SYNC_STEP_1};
use crate::rooms::{PeerIdentity, RoomHub};
use crate::store::{
    role_to_db_str, CreateDocInput, DbStore, DocListPage, DocListQuery, DocMetaChanges, DocRecord,
    DocStatusFilter, FolderFilter, NewAuditLog, UserRecord, DEFAULT_LIST_LIMIT, DEFAULT_OWNER_ID,
};

const WS_PING_INTERVAL: Duration = Duration::from_secs(20);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const AUTH_RATE_LIMIT_MAX_ATTEMPTS: usize = 10;
const AUTH_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const AUTH_RATE_LIMIT_MAX_KEYS: usize = 4096;
const OIDC_LOGIN_RATE_LIMIT_MAX_ATTEMPTS: usize = 30;

#[derive(Clone)]
pub struct AppState {
    demo_size: Arc<tokio::sync::Mutex<Option<(tokio::time::Instant, bool)>>>,
    demo_reset_at: Option<i64>,
    pub config: Arc<Config>,
    pub trusted_proxies: Arc<Vec<IpCidr>>,
    pub store: DbStore,
    pub room_hub: RoomHub,
    pub csp_header: HeaderValue,
    pub cookie_policy: CookiePolicy,
    pub oidc: Option<OidcRuntime>,
    notifications: notifications::Broadcast,
    deliveries: Option<tokio::sync::mpsc::Sender<webhooks::Delivery>>,
    zip_exports: Arc<tokio::sync::Semaphore>,
    guest_signins: Arc<crate::auth::rate_limit::GuestSignins>,
    guest_sockets: Arc<DemoQuota>,
    guest_folders: Arc<DemoQuota>,
    guest_comments: Arc<DemoQuota>,
    guest_docs: Arc<DemoQuota>,
    guest_imports: Arc<DemoQuota>,
    guest_versions: Arc<DemoQuota>,
    pub local_login_ip_limiter: Arc<RateLimiter>,
    pub local_login_email_limiter: Arc<RateLimiter>,
    pub link_unlock_ip_limiter: Arc<RateLimiter>,
    pub link_unlock_link_limiter: Arc<RateLimiter>,
    pub oidc_login_ip_limiter: Arc<RateLimiter>,
}

#[derive(Debug, Serialize)]
pub struct ApiEnvelope<T> {
    pub data: T,
}

#[derive(Debug, Serialize)]
pub struct ApiErrorEnvelope {
    pub error: ApiErrorBody,
}

#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub db: &'static str,
}

#[derive(Debug, Deserialize)]
pub struct WsConnectQuery {
    schema: Option<String>,
    pub name: Option<String>,
    pub role: Option<String>,
    pub color: Option<u8>,
    sync: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListDocsParams {
    #[serde(rename = "teamId")]
    pub team_id: Option<Uuid>,
    pub scope: Option<DocScope>,
    pub q: Option<String>,
    pub status: Option<String>,
    pub tag: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    #[serde(rename = "folderId")]
    pub folder_id: Option<Uuid>,
    #[serde(default)]
    pub unfiled: bool,
    #[serde(rename = "includeSubfolders", default)]
    pub include_subfolders: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocScope {
    Personal,
    All,
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateDocRequest {
    #[serde(rename = "templateId")]
    pub template_id: Option<String>,
    pub markdown: Option<String>,
    #[serde(rename = "teamId")]
    pub team_id: Option<Uuid>,
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub slug: Option<String>,
    #[serde(rename = "folderId")]
    pub folder_id: Option<Uuid>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateDocMetaRequest {
    pub trashed: Option<bool>,
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
    /// Omitted keeps the folder; `null` moves the document to the root.
    #[serde(rename = "folderId", default, deserialize_with = "folders::present")]
    pub folder_id: Option<Option<Uuid>>,
}

fn build_csp_header(public_url: &str) -> HeaderValue {
    let connect_src = if public_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("https://")
    {
        "connect-src 'self' wss:"
    } else {
        "connect-src 'self' ws: wss:"
    };
    let policy = format!(
        "default-src 'self'; img-src 'self' data: blob:; font-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; {connect_src}; object-src 'none'; base-uri 'self'; frame-ancestors 'none'"
    );
    HeaderValue::from_str(&policy).expect("CSP policy header must be valid ASCII")
}

pub async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    app: Router,
    hub: RoomHub,
    signal: impl std::future::Future<Output = ()>,
) -> Result<(), ServerError> {
    let lock = hub.store().serve_lock().await?;
    serve_with_lock(listener, app, hub, lock, signal).await
}

pub async fn serve_with_lock(
    listener: tokio::net::TcpListener,
    app: Router,
    hub: RoomHub,
    serve_lock: crate::store::sync::ServeLock,
    signal: impl std::future::Future<Output = ()>,
) -> Result<(), ServerError> {
    use std::future::IntoFuture;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = stopped.await;
    })
    .into_future();
    tokio::pin!(server);
    let (result, saved) = tokio::select! {
        result = &mut server => (result, hub.shutdown_all().await),
        () = signal => {
            hub.ws_lifetime.send_replace(true);
            let _ = stop.send(());
            let drain = async {
                let result = server.await;
                hub.ws_lifetime.closed().await;
                result
            };
            let (saved, result) = tokio::join!(hub.shutdown_all(), tokio::time::timeout(Duration::from_secs(10), drain));
            (result.unwrap_or_else(|_| {
                tracing::warn!("timed out draining server connections");
                Ok(())
            }), saved)
        }
    };
    // Hold the lock until git-sync can write without racing live rooms.
    serve_lock.release().await;
    saved?;
    result.map_err(ServerError::Serve)
}

pub fn build_app(mut config: Config, store: DbStore) -> (Router, RoomHub) {
    if config.demo.enabled {
        config.server.max_doc_bytes = config.server.max_doc_bytes.min(config.demo.max_doc_bytes);
    }
    let room_hub = RoomHub::with_idle_timeout(
        store.clone(),
        config.server.max_doc_bytes,
        Duration::from_secs(config.server.idle_unload_secs),
        config.crdt.clone(),
    );
    configured_app(config, store, room_hub)
}

pub fn build_app_with_hub(config: Config, store: DbStore, room_hub: RoomHub) -> Router {
    configured_app(config, store, room_hub).0
}

fn configured_app(config: Config, store: DbStore, mut room_hub: RoomHub) -> (Router, RoomHub) {
    if config.demo.enabled {
        room_hub.enable_demo_history_limits();
    }
    assets::initialize();
    let csp_header = build_csp_header(&config.app.public_url);
    let cookie_policy = CookiePolicy::from_public_url(&config.app.public_url);
    let trusted_proxies = Arc::new(
        config
            .server
            .parse_trusted_proxies()
            .expect("trusted_proxies must be validated before building app"),
    );
    let oidc = config.oidc.as_ref().map(|oidc_cfg| {
        OidcRuntime::new(oidc_cfg.clone(), &config.app.public_url)
            .expect("OIDC HTTP client initialization must succeed")
    });
    let deliveries = (!config.demo.enabled).then(|| webhooks::worker(&config, &store, &room_hub));
    let signins = config.demo.max_signins;
    let state = AppState {
        demo_size: Arc::default(),
        demo_reset_at: config.demo.enabled.then(|| {
            time::OffsetDateTime::now_utc().unix_timestamp() + i64::from(config.demo.reset_interval)
        }),
        notifications: tokio::sync::broadcast::channel(256).0,
        deliveries,
        guest_sockets: Arc::new(DemoQuota::new(
            config.demo.max_sockets_per_guest,
            config.demo.max_sockets,
            0,
        )),
        guest_folders: Arc::new(DemoQuota::new(16, signins.div_ceil(2), 0)),
        guest_comments: Arc::new(DemoQuota::new(32, signins.saturating_mul(2), 256)),
        guest_docs: Arc::new(DemoQuota::new(8, signins.div_ceil(3), 0)),
        guest_imports: Arc::new(DemoQuota::new(5, signins.div_ceil(4), 0)),
        guest_versions: Arc::new(DemoQuota::new(8, signins.div_ceil(2), 64)),
        guest_signins: Arc::default(),
        config: Arc::new(config),
        trusted_proxies,
        store,
        room_hub: room_hub.clone(),
        csp_header,
        cookie_policy,
        oidc,
        zip_exports: Arc::new(tokio::sync::Semaphore::new(4)),
        local_login_ip_limiter: Arc::new(RateLimiter::new(
            AUTH_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW,
            AUTH_RATE_LIMIT_MAX_KEYS,
        )),
        local_login_email_limiter: Arc::new(RateLimiter::new(
            AUTH_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW,
            AUTH_RATE_LIMIT_MAX_KEYS,
        )),
        link_unlock_ip_limiter: Arc::new(RateLimiter::new(
            AUTH_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW,
            AUTH_RATE_LIMIT_MAX_KEYS,
        )),
        link_unlock_link_limiter: Arc::new(RateLimiter::new(
            AUTH_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW,
            AUTH_RATE_LIMIT_MAX_KEYS,
        )),
        oidc_login_ip_limiter: Arc::new(RateLimiter::new(
            OIDC_LOGIN_RATE_LIMIT_MAX_ATTEMPTS,
            AUTH_RATE_LIMIT_WINDOW,
            AUTH_RATE_LIMIT_MAX_KEYS,
        )),
    };

    let rest = rest_routes(&state);
    let mcp = crate::mcp::routes(rest.clone().with_state(state.clone()));
    let app = rest
        .merge(mcp)
        .route("/metrics", get(metrics_handler))
        .fallback(assets::serve)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_context_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            response_middleware,
        ))
        .with_state(state);
    (app, room_hub)
}

fn rest_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v1/health", get(health_handler))
        .route("/api/v1/auth/guest", post(auth::guest_login_handler))
        // Auth routes
        .route("/api/v1/auth/me", get(auth::auth_me_handler))
        .route("/api/v1/auth/oidc/login", get(auth::oidc_login_handler))
        .route(
            "/api/v1/auth/oidc/callback",
            get(auth::oidc_callback_handler),
        )
        .route(
            "/api/v1/auth/mobile/oidc/start",
            post(auth::mobile_oidc_start_handler),
        )
        .route(
            "/api/v1/auth/mobile/oidc/complete",
            post(auth::mobile_oidc_complete_handler),
        )
        .route("/api/v1/auth/local/login", post(auth::local_login_handler))
        .route("/api/v1/auth/logout", post(auth::logout_handler))
        // Share-link redemption routes
        .route("/s/resume", get(auth::resume_share_link_handler))
        .route("/s/{token}", get(auth::redeem_share_link_handler))
        .route(
            "/api/v1/share-links/unlock",
            post(auth::unlock_share_link_handler),
        )
        // Users & Admin Audit
        .route("/api/v1/users", get(acl::search_users_handler))
        // Documents, Members, Share Links & Per-Doc Audit
        .route(
            "/api/v1/docs",
            get(list_docs_handler).post(create_doc_handler),
        )
        .route(
            "/api/v1/docs/{id_or_slug}",
            get(get_doc_handler)
                .patch(update_doc_handler)
                .delete(trash_doc_handler),
        )
        .route("/api/v1/docs/{id}/restore", post(restore_doc_handler))
        .route(
            "/api/v1/docs/{id}/members",
            get(acl::list_doc_members_handler).post(acl::upsert_doc_member_handler),
        )
        .route(
            "/api/v1/docs/{id}/members/{user_id}",
            patch(acl::update_doc_member_handler).delete(acl::remove_doc_member_handler),
        )
        .route(
            "/api/v1/docs/{id}/share-links",
            get(acl::list_share_links_handler).post(acl::create_share_link_handler),
        )
        .route(
            "/api/v1/docs/{id}/share-links/{link_id}",
            delete(acl::revoke_share_link_handler),
        )
        .route(
            "/api/v1/docs/{id}/audit-logs",
            get(acl::doc_audit_logs_handler),
        )
        .merge(tokens::routes())
        .merge(templates::routes())
        .merge(folders::routes())
        .merge(teams::routes(state.clone()))
        .merge(comments::routes())
        .merge(notifications::routes(state.clone()))
        .merge(versions::routes())
        .merge(approvals::routes())
        .route(
            "/api/v1/docs/{id}/attachments",
            post(attachments::upload).layer(DefaultBodyLimit::max(
                state.config.storage.max_attachment_bytes,
            )),
        )
        .route("/api/v1/attachments/{id}", get(attachments::download))
        .route("/api/v1/docs/{id}/export", get(export::download))
        .route(
            "/api/v1/docs/{id}/import-markdown",
            post(export::import_markdown).layer(DefaultBodyLimit::max(
                if state.config.demo.enabled {
                    128 * 1024
                } else {
                    4 * 1024 * 1024
                },
            )),
        )
        .route("/api/v1/docs/{id_or_slug}/ws", get(doc_ws_handler))
}

pub(crate) fn error_response(
    status: StatusCode,
    code: &'static str,
    message: impl Into<String>,
) -> Response {
    (
        status,
        Json(ApiErrorEnvelope {
            error: ApiErrorBody {
                code,
                message: message.into(),
            },
        }),
    )
        .into_response()
}

pub(crate) fn server_error_to_response(err: ServerError) -> Response {
    match err {
        ServerError::Conflict { code, message } => {
            error_response(StatusCode::CONFLICT, code, message)
        }
        ServerError::InvalidInput { code, message } => {
            error_response(StatusCode::BAD_REQUEST, code, message)
        }
        ServerError::Unauthorized { code, message } => {
            error_response(StatusCode::UNAUTHORIZED, code, message)
        }
        ServerError::Forbidden { code, message } => {
            error_response(StatusCode::FORBIDDEN, code, message)
        }
        ServerError::NotFound { code, message } => {
            error_response(StatusCode::NOT_FOUND, code, message)
        }
        ServerError::Gone { code, message } => error_response(StatusCode::GONE, code, message),
        ServerError::RateLimited { message } => {
            error_response(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", message)
        }
        ServerError::AuthUpstream(message) => {
            error_response(StatusCode::BAD_GATEWAY, "AUTH_UPSTREAM_ERROR", message)
        }
        ServerError::DocNotFound(id) => error_response(
            StatusCode::NOT_FOUND,
            "DOC_NOT_FOUND",
            format!("document '{id}' was not found"),
        ),
        ServerError::DocTrashed(id) => error_response(
            StatusCode::GONE,
            "DOC_TRASHED",
            format!("document '{id}' is in trash"),
        ),
        ServerError::SlugConflict(slug) => error_response(
            StatusCode::CONFLICT,
            "SLUG_CONFLICT",
            format!("document slug '{slug}' is already in use"),
        ),
        other => {
            tracing::error!(error = %other, "internal server error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL_ERROR",
                "an internal server error occurred",
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_audit(
    store: &DbStore,
    ctx: &RequestContext,
    actor_user_id: Option<Uuid>,
    actor_link_id: Option<Uuid>,
    actor_anon_id: Option<String>,
    doc_id: Option<Uuid>,
    action: &str,
    metadata: JsonValue,
) {
    let entry = NewAuditLog {
        actor_token_id: ctx.token_id(),
        actor_user_id,
        actor_link_id,
        actor_anon_id,
        ip_addr: ctx.ip_addr.clone(),
        user_agent: ctx.user_agent.clone(),
        doc_id,
        action: action.to_owned(),
        metadata,
    };
    if let Err(err) = store.insert_audit_log(entry).await {
        tracing::error!(action, error = %err, "failed to record audit log entry");
    }
}

pub(crate) async fn require_authenticated_user(
    ctx: &RequestContext,
    config: &Config,
    store: &DbStore,
) -> Result<UserRecord, ServerError> {
    if let Some(user) = &ctx.session_user {
        return Ok(user.clone());
    }
    if config.auth.dev_open_access {
        return store
            .get_user_by_id(DEFAULT_OWNER_ID)
            .await?
            .ok_or_else(|| ServerError::Unauthorized {
                code: "UNAUTHORIZED",
                message: "workspace owner account is missing".to_owned(),
            });
    }
    Err(ServerError::Unauthorized {
        code: "UNAUTHORIZED",
        message: "authentication is required".to_owned(),
    })
}

async fn require_doc_role(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    doc: &DocRecord,
    min_role: Role,
    mode: DocAccessMode,
) -> Result<EffectiveDocAccess, ServerError> {
    let access = resolve_doc_access_with_mode(
        headers,
        ctx,
        doc,
        state.cookie_policy,
        &state.config,
        &state.store,
        mode,
    )
    .await?;
    let Some(access) = access else {
        if ctx.session_user.is_none() {
            return Err(ServerError::Unauthorized {
                code: "UNAUTHORIZED",
                message: "authentication or a valid share link is required".to_owned(),
            });
        }
        return Err(ServerError::Forbidden {
            code: "FORBIDDEN",
            message: "you do not have access to this document".to_owned(),
        });
    };

    if access.role < min_role {
        return Err(ServerError::Forbidden {
            code: "FORBIDDEN",
            message: format!(
                "this action requires at least '{}' access",
                role_to_db_str(min_role)
            ),
        });
    }
    Ok(access)
}

pub(crate) async fn load_doc_and_authorize(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    doc_id: Uuid,
    min_role: Role,
) -> Result<(DocRecord, EffectiveDocAccess), ServerError> {
    load_doc_and_authorize_with_mode(
        state,
        headers,
        ctx,
        doc_id,
        min_role,
        DocAccessMode::ActiveLink,
    )
    .await
}

async fn load_doc_and_authorize_with_mode(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &RequestContext,
    doc_id: Uuid,
    min_role: Role,
    mode: DocAccessMode,
) -> Result<(DocRecord, EffectiveDocAccess), ServerError> {
    let doc = match state.store.get_doc_by_id(doc_id).await? {
        Some(doc) => doc,
        None => {
            if ctx.session_user.is_none() && !state.config.auth.dev_open_access {
                return Err(ServerError::Unauthorized {
                    code: "UNAUTHORIZED",
                    message: "authentication or a valid share link is required".to_owned(),
                });
            }
            return Err(ServerError::DocNotFound(doc_id.to_string()));
        }
    };

    let access = require_doc_role(state, headers, ctx, &doc, min_role, mode).await?;

    Ok((doc, access))
}

fn bearer_challenge(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn demo_allowed(req: &Request) -> bool {
    let method = req.method().as_str();
    let Some(route) = req.extensions().get::<axum::extract::MatchedPath>() else {
        let path = req.uri().path();
        return matches!(method, "GET" | "HEAD")
            && (matches!(path, "/" | "/login" | "/favicon.ico" | "/index.html")
                || ["/assets/", "/fonts/", "/d/"]
                    .iter()
                    .any(|prefix| path.starts_with(prefix)));
    };
    if route.as_str() == "/healthz" {
        return matches!(method, "GET" | "HEAD");
    }
    let Some(path) = route.as_str().strip_prefix("/api/v1/") else {
        return false;
    };
    matches!(
        (method, path),
        (
            "GET" | "HEAD",
            "health"
                | "auth/me"
                | "users"
                | "docs"
                | "docs/{id_or_slug}"
                | "docs/{id_or_slug}/ws"
                | "docs/{id}/members"
                | "docs/{id}/audit-logs"
                | "docs/{id}/export"
                | "docs/{id}/backlinks"
                | "docs/{id}/teams"
                | "teams"
                | "teams/{id}"
                | "templates"
                | "folders"
                | "docs/{id}/comments"
                | "docs/{id}/mentions"
                | "docs/{id}/versions"
                | "docs/{id}/versions/{ver_id}"
                | "docs/{id}/versions/{ver_id}/diff"
                | "docs/{id}/approvals"
                | "docs/{id}/approvals/diff"
                | "notifications"
                | "notifications/unread-count"
                | "notifications/stream"
        ) | (
            "POST",
            "auth/guest"
                | "folders"
                | "auth/logout"
                | "docs"
                | "docs/{id}/restore"
                | "docs/{id}/import-markdown"
                | "docs/{id}/suggestions/resolve"
                | "docs/{id}/review-request"
                | "docs/{id}/approvals"
                | "docs/{id}/comments"
                | "docs/{id}/comments/{comment_id}/messages"
                | "docs/{id}/comments/{comment_id}/resolve"
                | "docs/{id}/comments/{comment_id}/reopen"
                | "docs/{id}/versions"
                | "docs/{id}/versions/{ver_id}/restore"
                | "notifications/{id}/read"
                | "notifications/read-all"
        ) | (
            "PATCH",
            "folders/{id}"
                | "docs/{id_or_slug}"
                | "docs/{id}/comments/{comment_id}/messages/{message_id}"
                | "docs/{id}/comments/{comment_id}/anchor"
        ) | (
            "DELETE",
            "folders/{id}"
                | "docs/{id_or_slug}"
                | "docs/{id}/comments/{comment_id}/messages/{message_id}"
        )
    )
}

const DEMO_FULL_MESSAGE: &str = "Demo storage is full. Editing resumes after the reset.";

impl AppState {
    async fn demo_full(&self) -> Result<bool, ServerError> {
        let mut sample = self.demo_size.lock().await;
        if let Some((at, full)) = *sample {
            if full || at.elapsed() < Duration::from_secs(2) {
                return Ok(full);
            }
        }
        let full = self.store.database_bytes().await? >= self.config.demo.max_database_bytes;
        *sample = Some((tokio::time::Instant::now(), full));
        Ok(full)
    }
}

async fn request_context_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_mcp = path == "/mcp";
    if state.config.demo.enabled && !demo_allowed(&req) {
        return error_response(
            StatusCode::FORBIDDEN,
            "DEMO_RESTRICTED",
            "This action is disabled in the public demo.",
        );
    }
    if state.config.demo.enabled && !req.method().is_safe() {
        match state.demo_full().await {
            Ok(true) => {
                return error_response(
                    StatusCode::INSUFFICIENT_STORAGE,
                    "DEMO_FULL",
                    DEMO_FULL_MESSAGE,
                )
            }
            Err(err) => return server_error_to_response(err),
            Ok(false) => {}
        }
    }
    let serves_html = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_none()
        && assets::serves_html(path, req.method());
    let needs_context = (path.starts_with("/api/")
        && (path != "/api/v1/health" || req.headers().contains_key(header::AUTHORIZATION)))
        || path.starts_with("/s/")
        || path == "/mcp"
        || serves_html;
    if !needs_context {
        return next.run(req).await;
    }

    if is_mcp && !validate_ws_origin(req.headers(), &state.config) {
        return error_response(
            StatusCode::FORBIDDEN,
            "INVALID_ORIGIN",
            "request origin is not allowed",
        );
    }
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);

    let mut ctx = match extract_request_context(
        req.headers(),
        peer_addr,
        &state.trusted_proxies,
        state.cookie_policy,
        &state.store,
        (path != notifications::STREAM_PATH).then_some(state.config.auth.session_ttl_days),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(err) if is_mcp && matches!(err, ServerError::Unauthorized { .. }) => {
            return bearer_challenge(server_error_to_response(err))
        }
        // The page can load without a session. The app then reports the error itself.
        Err(_) if serves_html => return next.run(req).await,
        Err(err) => return server_error_to_response(err),
    };

    let reservation = if state.config.demo.enabled && !req.method().is_safe() {
        match demo::reserve(&state, &mut req, &ctx).await {
            Ok(permit) => permit,
            Err((status, code, message)) => return error_response(status, code, message),
        }
    } else {
        None
    };
    if state.config.demo.enabled {
        ctx.ip_addr = None;
        ctx.user_agent = None;
    }
    if is_mcp
        && req.method() == axum::http::Method::POST
        && ctx.api_token.is_none()
        && !state.config.auth.dev_open_access
    {
        return bearer_challenge(error_response(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "bearer token required",
        ));
    }
    let slide_raw_token = if ctx.session_slid {
        ctx.raw_session_token.clone()
    } else {
        None
    };

    req.extensions_mut().insert(ctx);
    let mut res = if let Some(permit) = reservation {
        // The room may commit after a client disconnects. Finish accounting with the handler.
        match tokio::spawn(async move {
            let response = next.run(req).await;
            if !response.status().is_success() {
                permit.refund();
            }
            response
        })
        .await
        {
            Ok(response) => response,
            Err(err) => {
                tracing::error!(%err, "demo write handler failed");
                error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "Demo write failed.",
                )
            }
        }
    } else {
        next.run(req).await
    };
    if let Some(raw_token) = slide_raw_token {
        let cookie_name = state.cookie_policy.session_cookie_name();
        let prefix = format!("{cookie_name}=");
        let already_set = res.headers().get_all(header::SET_COOKIE).iter().any(|val| {
            val.to_str()
                .is_ok_and(|s| s.trim_start().starts_with(&prefix))
        });
        if !already_set {
            res.headers_mut().append(
                header::SET_COOKIE,
                state.cookie_policy.build_set_cookie(
                    cookie_name,
                    &raw_token,
                    state.config.auth.session_ttl_days * 86_400,
                ),
            );
        }
    }

    res
}

async fn response_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let is_mcp = req.uri().path() == "/mcp";
    let mut res = next.run(req).await;
    let metrics = &state.room_hub.metrics;
    metrics.record_http(method.as_str(), res.status().as_u16());
    if is_mcp {
        let failed =
            !res.status().is_success() || res.extensions().get::<crate::mcp::McpError>().is_some();
        metrics.mcp_requests[usize::from(failed)]
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let headers = res.headers_mut();
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(state.csp_header.clone());
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

async fn metrics_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let cfg = &state.config.metrics;
    if !cfg.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(expected) = cfg.bearer_token.as_ref().filter(|s| !s.is_empty()) {
        let supplied = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"));
        if !supplied.is_some_and(|(_, token)| {
            crate::auth::tokens::constant_time_eq(
                &Sha256::digest(expected.as_bytes()),
                &Sha256::digest(token.as_bytes()),
            )
        }) {
            return bearer_challenge(StatusCode::UNAUTHORIZED.into_response());
        }
    }
    (
        [
            (
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        state.room_hub.metrics.render(state.store.backend_name()),
    )
        .into_response()
}

async fn health_handler(State(state): State<AppState>) -> Response {
    if let Err(err) = state.store.ping().await {
        tracing::error!(error = %err, "database health check failed");
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "DB_UNAVAILABLE",
            "database is temporarily unavailable",
        );
    }
    (
        StatusCode::OK,
        Json(ApiEnvelope {
            data: HealthResponse {
                status: "ok",
                version: env!("CARGO_PKG_VERSION"),
                db: state.store.backend_name(),
            },
        }),
    )
        .into_response()
}

async fn list_docs_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    params_res: Result<Query<ListDocsParams>, QueryRejection>,
) -> Response {
    let Query(params) = match params_res {
        Ok(q) => q,
        Err(rejection) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            );
        }
    };

    match list_docs(&state, &ctx, params).await {
        Ok(page) => Json(page).into_response(),
        Err(err) => server_error_to_response(err),
    }
}

async fn list_docs(
    state: &AppState,
    ctx: &RequestContext,
    params: ListDocsParams,
) -> Result<ApiEnvelope<DocListPage>, ServerError> {
    let scoped_user_id = if let Some(user) = &ctx.session_user {
        Some(user.id)
    } else if state.config.auth.dev_open_access {
        None
    } else {
        return Err(ServerError::Unauthorized {
            code: "UNAUTHORIZED",
            message: "authentication is required to list documents".into(),
        });
    };

    let status = match params.status.as_deref() {
        Some(raw) => DocStatusFilter::parse(raw)?,
        None => DocStatusFilter::All,
    };
    let folder = match (params.folder_id, params.unfiled, params.include_subfolders) {
        (None, false, false) => FolderFilter::Any,
        (None, true, false) => FolderFilter::Unfiled,
        (Some(id), false, false) => FolderFilter::In(id),
        (Some(id), false, true) => FolderFilter::Within(id),
        _ => {
            return Err(ServerError::InvalidInput {
                code: "INVALID_QUERY",
                message: "use folderId (optionally with includeSubfolders) or unfiled, not both"
                    .into(),
            });
        }
    };

    let query = DocListQuery {
        token_doc_id: ctx.api_token.as_ref().and_then(|t| t.doc_id),
        token_team_id: ctx.api_token.as_ref().and_then(|t| t.team_id),
        q: params.q,
        team_id: params.team_id,
        personal: matches!(params.scope, Some(DocScope::Personal)),
        status,
        tag: params.tag,
        limit: params.limit.unwrap_or(DEFAULT_LIST_LIMIT),
        offset: params.offset.unwrap_or(0),
        user_id: scoped_user_id,
        folder,
    };

    let mut page = state.store.list_docs(&query).await?;
    if let Some(token) = &ctx.api_token {
        for doc in &mut page.items {
            doc.effective_role = doc.effective_role.map(|r| r.min(token.role_ceiling));
        }
    }
    Ok(ApiEnvelope { data: page })
}

async fn create_doc_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    body: Bytes,
) -> Response {
    let user = match require_authenticated_user(&ctx, &state.config, &state.store).await {
        Ok(u) => u,
        Err(err) => return server_error_to_response(err),
    };

    let mut req: CreateDocRequest = if body.is_empty() {
        CreateDocRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_JSON",
                    format!("invalid JSON request body: {err}"),
                );
            }
        }
    };

    if let Some(token) = &ctx.api_token {
        if token.doc_id.is_some() {
            return server_error_to_response(crate::auth::tokens::scope_denied("new document"));
        }
        if token
            .team_id
            .is_some_and(|team| req.team_id.is_some_and(|id| id != team))
        {
            return server_error_to_response(crate::auth::tokens::scope_denied("team"));
        }
        if !token.role_ceiling.can_edit() {
            return error_response(StatusCode::FORBIDDEN, "FORBIDDEN", "edit access required");
        }
        req.team_id = req.team_id.or(token.team_id);
    }
    if let Some(id) = &req.template_id {
        if req.markdown.as_ref().is_some_and(|text| !text.is_empty()) {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_INPUT",
                "choose markdown or templateId",
            );
        }
        let template = match templates::lookup(&state, &ctx, &user, id).await {
            Ok(template) => template,
            Err(err) => return server_error_to_response(err),
        };
        if req.title.as_deref().is_none_or(|s| s.trim().is_empty()) {
            req.title = (id != "builtin:blank").then_some(template.name);
        }
        req.markdown = Some(template.body_md);
    }
    if let Some(folder) = req.folder_id {
        if let Err(err) =
            folders::check_doc_folder(&state, &ctx, folder, req.team_id, user.id).await
        {
            return server_error_to_response(err);
        }
    }
    let input = CreateDocInput {
        title: req.title,
        team_id: req.team_id,
        folder_id: req.folder_id,
        tags: req.tags,
        slug: req.slug,
        owner_id: Some(user.id),
    };

    let actor = ctx.user_actor(
        &user,
        ctx.api_token
            .as_ref()
            .map_or(Role::Owner, |t| t.role_ceiling),
    );
    let snapshot = match crate::store::build_initial_doc_snapshot(
        req.markdown.as_deref().map(|text| (text, actor)),
        state.config.server.max_doc_bytes,
    ) {
        Ok(s) => s,
        Err(e) => return server_error_to_response(e),
    };
    let warnings = snapshot.warnings.clone();
    match state.store.create_doc_with_snapshot(input, snapshot).await {
        Ok(mut doc) => {
            if doc.team_id.is_some() {
                state.room_hub.notify_acl_change(doc.id).await;
            }
            doc.effective_role = Some(
                ctx.api_token
                    .as_ref()
                    .map_or(Role::Owner, |t| t.role_ceiling),
            );
            let mut metadata = json!({
                "title": doc.title,
                "slug": doc.slug,
                "teamId": doc.team_id,
                "folderId": doc.folder_id,
            });
            if let Some(id) = req.template_id {
                metadata["templateId"] = json!(id);
            }
            record_audit(
                &state.store,
                &ctx,
                Some(user.id),
                None,
                None,
                Some(doc.id),
                "doc.create",
                metadata,
            )
            .await;
            (
                StatusCode::CREATED,
                Json(json!({"data":doc, "warnings": warnings})),
            )
                .into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn get_doc_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_or_slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let found = if let Ok(uuid) = Uuid::parse_str(&id_or_slug) {
        state.store.get_doc_by_id(uuid).await
    } else {
        state.store.get_doc_by_slug(&id_or_slug).await
    };

    let mut doc = match found {
        Ok(Some(doc)) => doc,
        Ok(None) => {
            if ctx.session_user.is_none() && !state.config.auth.dev_open_access {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "UNAUTHORIZED",
                    "authentication or a valid share link is required",
                );
            }
            return server_error_to_response(ServerError::DocNotFound(id_or_slug));
        }
        Err(err) => return server_error_to_response(err),
    };

    let access = match require_doc_role(
        &state,
        &headers,
        &ctx,
        &doc,
        Role::View,
        DocAccessMode::ActiveLink,
    )
    .await
    {
        Ok(access) => access,
        Err(err) => return server_error_to_response(err),
    };

    doc.effective_role = Some(access.role);
    (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
}

async fn update_doc_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
    payload_res: Result<Json<UpdateDocMetaRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return error_response(rejection.status(), "INVALID_JSON", rejection.body_text());
        }
    };

    let Ok(id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let required = if body.trashed.is_some() {
        Role::Owner
    } else {
        Role::Edit
    };
    let (existing, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, id, required).await {
            Ok(value) => value,
            Err(e) => return server_error_to_response(e),
        };
    if let Some(Some(folder)) = body.folder_id {
        if let Err(err) =
            folders::check_doc_folder(&state, &ctx, folder, existing.team_id, existing.owner_id)
                .await
        {
            return server_error_to_response(err);
        }
    }
    let changes = DocMetaChanges {
        title: body.title,
        tags: body.tags,
        trashed: body.trashed,
        folder: body.folder_id,
    };
    match state.store.update_doc_metadata(id, changes).await {
        Ok((mut doc, transition)) => {
            doc.effective_role = Some(access.role);
            if body.trashed == Some(true) {
                if let Err(err) = state.room_hub.notify_doc_trashed(id).await {
                    return server_error_to_response(err);
                }
            } else {
                if body.trashed == Some(false) {
                    state.room_hub.notify_doc_restored(id).await;
                }
                state
                    .room_hub
                    .broadcast_doc_event(id, DocEvent::Updated(&doc))
                    .await;
            }
            if let Some(trashed) = transition {
                record_trash_audit(&state, &ctx, &access, &doc, trashed).await;
            }
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn record_trash_audit(
    state: &AppState,
    ctx: &RequestContext,
    access: &EffectiveDocAccess,
    doc: &DocRecord,
    trashed: bool,
) {
    let action = if trashed { "doc.trash" } else { "doc.restore" };
    record_audit(
        &state.store,
        ctx,
        access.user.as_ref().map(|u| u.id),
        None,
        None,
        Some(doc.id),
        action,
        json!({"slug":doc.slug}),
    )
    .await;
}

async fn trash_doc_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (_existing, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    match state.store.trash_doc(id).await {
        Ok(mut doc) => {
            doc.effective_role = Some(access.role);
            if let Err(err) = state.room_hub.notify_doc_trashed(doc.id).await {
                return server_error_to_response(err);
            }
            record_trash_audit(&state, &ctx, &access, &doc, true).await;
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn restore_doc_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id_raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    let (_existing, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, id, Role::Owner).await {
            Ok(ok) => ok,
            Err(err) => return server_error_to_response(err),
        };

    match state.store.restore_doc(id).await {
        Ok(mut doc) => {
            state.room_hub.notify_doc_restored(id).await;
            doc.effective_role = Some(access.role);
            state
                .room_hub
                .broadcast_doc_event(doc.id, DocEvent::Updated(&doc))
                .await;
            record_trash_audit(&state, &ctx, &access, &doc, false).await;
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn doc_ws_handler(
    Path(id_or_slug): Path<String>,
    query_res: Result<Query<WsConnectQuery>, QueryRejection>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
    if !validate_ws_origin(&headers, &state.config) {
        return error_response(
            StatusCode::FORBIDDEN,
            "ORIGIN_NOT_ALLOWED",
            "WebSocket Origin header is not allowed",
        );
    }

    let Query(query) = match query_res {
        Ok(parsed) => parsed,
        Err(rejection) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                rejection.body_text(),
            );
        }
    };
    if id_or_slug.is_empty() || id_or_slug.len() > 128 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            "document id must be 1..=128 characters",
        );
    }

    let doc = if let Ok(uuid) = Uuid::parse_str(&id_or_slug) {
        match state.store.get_doc_by_id(uuid).await {
            Ok(Some(found)) => found,
            Ok(None) => {
                if ctx.session_user.is_none() && !state.config.auth.dev_open_access {
                    return error_response(
                        StatusCode::UNAUTHORIZED,
                        "UNAUTHORIZED",
                        "authentication or a valid share link is required",
                    );
                }
                return server_error_to_response(ServerError::DocNotFound(id_or_slug));
            }
            Err(err) => return server_error_to_response(err),
        }
    } else if state.config.auth.dev_open_access && ctx.api_token.is_none() {
        match state.store.get_or_create_doc_by_slug(&id_or_slug).await {
            Ok(found) => found,
            Err(err) => return server_error_to_response(err),
        }
    } else {
        match state.store.get_doc_by_slug(&id_or_slug).await {
            Ok(Some(found)) => found,
            Ok(None) => {
                if ctx.session_user.is_none() {
                    return error_response(
                        StatusCode::UNAUTHORIZED,
                        "UNAUTHORIZED",
                        "authentication or a valid share link is required",
                    );
                }
                return server_error_to_response(ServerError::DocNotFound(id_or_slug));
            }
            Err(err) => return server_error_to_response(err),
        }
    };

    // Authorize BEFORE checking trashed_at so unauthenticated callers cannot probe trashed docs via 410.
    let access = match require_doc_role(
        &state,
        &headers,
        &ctx,
        &doc,
        Role::View,
        DocAccessMode::ActiveLink,
    )
    .await
    {
        Ok(access) => access,
        Err(err) => return server_error_to_response(err),
    };

    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(id_or_slug));
    }

    let identity = if access.dev_open_access {
        let display_name = query
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Anonymous")
            .chars()
            .take(48)
            .collect::<String>();

        let role = match query
            .role
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("view") => Role::View,
            Some("comment") => Role::Comment,
            Some("suggest") => Role::Suggest,
            Some("owner") => Role::Owner,
            _ => Role::Edit,
        };

        let color_index = query
            .color
            .map(|c| c % 8)
            .unwrap_or_else(|| deterministic_color_slot(&display_name));

        let actor_key = format!("session:{}", short_actor_digest(&display_name));
        PeerIdentity {
            user_id: None,
            link_id: None,
            grant_token_hash: None,
            api_token_hash: None,
            session_token_hash: None,
            session_expires_at: None,
            anon_id: None,
            link_expires_at: None,
            actor_key,
            display_name,
            avatar_url: None,
            color_index,
            role,
            ip_addr: ctx.ip_addr,
            user_agent: ctx.user_agent,
            dev_open_access: true,
        }
    } else {
        PeerIdentity {
            user_id: access.user.as_ref().map(|u| u.id),
            link_id: access.link_id,
            grant_token_hash: access.grant_token_hash,
            api_token_hash: ctx.api_token.as_ref().map(|token| token.hash.clone()),
            session_token_hash: ctx.session_token_hash,
            session_expires_at: ctx.session_expires_at,
            anon_id: access.anon_id,
            link_expires_at: access.link_expires_at,
            actor_key: access.actor_key,
            display_name: access.display_name,
            avatar_url: access.avatar_url,
            color_index: access.color_index,
            role: access.role,
            ip_addr: ctx.ip_addr,
            user_agent: ctx.user_agent,
            dev_open_access: false,
        }
    };

    let max_msg = state.config.server.max_ws_message_bytes;
    let max_frame = max_msg.min(256 * 1024);
    let room_hub = state.room_hub.clone();
    let canonical_doc_id = doc.id;
    // Check before joining even an empty room. A peer can add new nodes at any time.
    if query.schema.as_deref() != Some("2") {
        // Older tabs only enter recovery on a binary auth error. Never register this socket.
        return ws.on_upgrade(move |mut socket| async move {
            let status = crate::rooms::protocol::AuthStatusPayload {
                ephemeral_key: String::new(),
                actor_key: identity.actor_key,
                display_name: identity.display_name,
                color_index: identity.color_index,
                role: Role::View,
                can_edit: false,
                can_suggest: false,
                can_comment: false,
                snapshot_epoch: 0,
                restore_epoch: doc.restore_epoch as u64,
                error_code: Some("ERR_EPOCH_STALE".into()),
                reason: Some("Copy your edits and reload Paraph.".into()),
                baseline_markdown: None,
            };
            if let Ok(frame) = crate::rooms::protocol::encode_auth_status(&status) {
                let _ = socket.send(Message::Binary(frame.into())).await;
            }
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4403,
                    reason: "Reload Paraph".into(),
                })))
                .await;
        });
    }
    let slot = if state.config.demo.enabled {
        let Some(slot) = state
            .guest_sockets
            .socket(identity.user_id.unwrap_or_default())
        else {
            // Browsers cannot read HTTP errors from a rejected WebSocket upgrade.
            return ws.on_upgrade(|mut socket| async move {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: 4429,
                        reason: "The demo is full right now. Try again in a few minutes.".into(),
                    })))
                    .await;
            });
        };
        Some(slot)
    } else {
        None
    };
    let initial_sync = query.sync.as_deref().and_then(InitialSync::from_query);

    // Upgraded sockets outlive the HTTP connection. Track them until Close is written.
    let lifetime = room_hub.ws_lifetime.subscribe();
    ws.max_message_size(max_msg)
        .max_frame_size(max_frame)
        .on_upgrade(move |socket| async move {
            let _lifetime = lifetime;
            let _slot = slot;
            run_peer_ws_loop(socket, state, canonical_doc_id, identity, initial_sync).await;
        })
}

async fn run_peer_ws_loop(
    mut socket: WebSocket,
    state: AppState,
    doc_id: Uuid,
    identity: PeerIdentity,
    initial_sync: Option<InitialSync>,
) {
    let room_hub = &state.room_hub;
    let _active = crate::metrics::Active::new(&room_hub.metrics.peers);
    room_hub
        .metrics
        .connections
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (room, mut reg) = match room_hub
        .join_room_with_sync(doc_id, identity, initial_sync)
        .await
    {
        Ok(joined) => joined,
        Err(_) if *room_hub.ws_lifetime.borrow() => {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "server shutting down".into(),
                })))
                .await;
            return;
        }
        Err(ServerError::DocTrashed(_)) => {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4410,
                    reason: "document trashed".into(),
                })))
                .await;
            return;
        }
        Err(ServerError::Unauthorized { .. }) => {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4401,
                    reason: "access revoked".into(),
                })))
                .await;
            return;
        }
        Err(_) => {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
    };

    let conn_id = reg.conn_id;
    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.tick().await;
    let mut last_activity = tokio::time::Instant::now();
    let idle_sleep = tokio::time::sleep_until(last_activity + WS_IDLE_TIMEOUT);
    tokio::pin!(idle_sleep);

    loop {
        tokio::select! {
            biased;
            close_res = &mut reg.close_rx => {
                while let Ok(frame) = reg.outbound_rx.try_recv() {
                    if !send_binary(&mut socket, frame).await {
                        break;
                    }
                }
                if let Ok((code, reason)) = close_res {
                    let _ = socket.send(Message::Close(Some(CloseFrame {
                        code,
                        reason: reason.into(),
                    }))).await;
                }
                break;
            }
            () = &mut idle_sleep => {
                let _ = socket.send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "idle timeout".into(),
                }))).await;
                break;
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(Message::Binary(bytes))) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep.as_mut().reset(last_activity + WS_IDLE_TIMEOUT);
                        // Only sync requests and ephemeral presence are read-only.
                        if state.config.demo.enabled && !matches!(bytes.as_ref(), [MSG_SYNC, SYNC_STEP_1, ..] | [MSG_EPHEMERAL, 0, ..]) {
                            let close = match state.demo_full().await {
                                Ok(false) => None,
                                Ok(true) => Some((4507, "DEMO_FULL: Demo storage is full until reset.")),
                                Err(err) => {
                                    tracing::error!(%err, "cannot check demo storage");
                                    Some((1011, "Cannot verify demo storage capacity"))
                                }
                            };
                            if let Some((code, reason)) = close {
                                let _ = socket.send(Message::Close(Some(CloseFrame {code, reason: reason.into()}))).await;
                                break;
                            }
                        }
                        room.handle_inbound(conn_id, bytes.to_vec()).await;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep.as_mut().reset(last_activity + WS_IDLE_TIMEOUT);
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_activity = tokio::time::Instant::now();
                        idle_sleep.as_mut().reset(last_activity + WS_IDLE_TIMEOUT);
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Ok(Message::Text(_))) => {
                        let _ = socket.send(Message::Close(Some(CloseFrame {
                            code: 1003,
                            reason: "binary frames required".into(),
                        }))).await;
                        break;
                    }
                    Some(Err(_)) => {
                        break;
                    }
                }
            }
            outbound = reg.outbound_rx.recv() => {
                match outbound {
                    Some(frame) => {
                        if !send_binary(&mut socket, frame).await {
                            break;
                        }
                    }
                    None => {
                        break;
                    }
                }
            }
            Ok(()) = reg.presence_rx.changed() => {
                let frame = reg.presence_rx.borrow_and_update().clone();
                if !send_binary(&mut socket, frame).await { break; }
            }
            _ = ping_interval.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }

    room.leave(conn_id).await;
}

async fn send_binary(socket: &mut WebSocket, frame: Bytes) -> bool {
    matches!(
        tokio::time::timeout(WS_IDLE_TIMEOUT, socket.send(Message::Binary(frame))).await,
        Ok(Ok(()))
    )
}

fn deterministic_color_slot(name: &str) -> u8 {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    digest[0] % 8
}

fn short_actor_digest(name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("{name}:{hex}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedOrigin {
    scheme: String,
    host: String,
    port: u16,
}

fn parse_origin_components(raw: &str, allow_path: bool) -> Option<ParsedOrigin> {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(r) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
    {
        ("https", r)
    } else if let Some(r) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("HTTP://"))
    {
        ("http", r)
    } else {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("https://") {
            ("https", &trimmed["https://".len()..])
        } else {
            let _ = lower.strip_prefix("http://")?;
            ("http", &trimmed["http://".len()..])
        }
    };

    let authority = if allow_path {
        rest.split(['/', '?', '#']).next()?
    } else {
        if rest.contains(['/', '?', '#']) {
            return None;
        }
        rest
    };

    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = parse_host_and_port(authority, default_port)?;
    Some(ParsedOrigin {
        scheme: scheme.to_owned(),
        host,
        port,
    })
}

fn parse_host_and_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (ipv6_str, tail) = rest.split_once(']')?;
        let ip: IpAddr = ipv6_str.parse().ok()?;
        let port = if tail.is_empty() {
            default_port
        } else {
            let port_str = tail.strip_prefix(':')?;
            port_str.parse::<u16>().ok()?
        };
        return Some((format!("[{ip}]"), port));
    }

    let (host_raw, port) = match trimmed.rsplit_once(':') {
        Some((h, port_str)) if !h.contains(':') => (h, port_str.parse::<u16>().ok()?),
        Some(_) => return None,
        None => (trimmed, default_port),
    };
    if host_raw.is_empty() || host_raw.chars().any(char::is_whitespace) {
        return None;
    }
    Some((host_raw.to_ascii_lowercase(), port))
}

fn is_loopback_origin_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unwrapped = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    unwrapped.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Validates the WebSocket `Origin` header (when present) to prevent Cross-Site WebSocket
/// Hijacking (CSWSH).
fn validate_ws_origin(headers: &HeaderMap, config: &Config) -> bool {
    let Some(origin_hdr) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin_str) = origin_hdr.to_str() else {
        return false;
    };
    let Some(origin) = parse_origin_components(origin_str, false) else {
        return false;
    };
    let Some(expected) = parse_origin_components(&config.app.public_url, true) else {
        return false;
    };

    if origin == expected {
        return true;
    }

    if config.auth.dev_open_access && is_loopback_origin_host(&origin.host) {
        if let Some(host_str) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
            let default_port = if expected.scheme == "https" { 443 } else { 80 };
            if let Some((req_host, req_port)) = parse_host_and_port(host_str, default_port) {
                if is_loopback_origin_host(&req_host)
                    && origin.scheme == expected.scheme
                    && origin.host == req_host
                    && origin.port == req_port
                {
                    return true;
                }
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_origin_validation_blocks_cswsh_and_allows_exact_origin() {
        let mut cfg = Config::default();
        cfg.app.public_url = "https://docs.example.com".to_owned();
        cfg.auth.dev_open_access = false;

        // No Origin header (non-browser client) -> allowed.
        assert!(validate_ws_origin(&HeaderMap::new(), &cfg));

        // Exact origin (default 443 implicit or explicit, case-insensitive) -> allowed.
        for good in ["https://docs.example.com", "HTTPS://DOCS.EXAMPLE.COM:443"] {
            let mut h = HeaderMap::new();
            h.insert(header::ORIGIN, HeaderValue::from_str(good).unwrap());
            assert!(validate_ws_origin(&h, &cfg), "expected '{good}' allowed");
        }

        // Cross-site, wrong scheme, wrong port, null, path injection -> rejected.
        for bad in [
            "null",
            "http://docs.example.com",
            "https://docs.example.com:8443",
            "https://docs.example.com.evil.com",
            "https://evil.example.com",
            "https://docs.example.com/path",
            "https://user@docs.example.com",
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::ORIGIN, HeaderValue::from_str(bad).unwrap());
            assert!(!validate_ws_origin(&h, &cfg), "expected '{bad}' rejected");
        }

        // dev_open_access allows ephemeral loopback port matching Host header, but rejects cross-origin.
        let mut dev_cfg = Config::default();
        dev_cfg.app.public_url = "http://127.0.0.1:8080".to_owned();
        dev_cfg.auth.dev_open_access = true;

        let mut h_match = HeaderMap::new();
        h_match.insert(header::HOST, HeaderValue::from_static("127.0.0.1:41234"));
        h_match.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:41234"),
        );
        assert!(validate_ws_origin(&h_match, &dev_cfg));

        let mut h_evil = HeaderMap::new();
        h_evil.insert(header::HOST, HeaderValue::from_static("127.0.0.1:41234"));
        h_evil.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example.com"),
        );
        assert!(!validate_ws_origin(&h_evil, &dev_cfg));
    }
}
