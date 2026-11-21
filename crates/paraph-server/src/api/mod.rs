use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use paraph_core::Role;
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::Config;
use crate::error::ServerError;
use crate::rooms::{PeerIdentity, RoomHub};
use crate::store::{CreateDocInput, DbStore, DocListQuery, DocStatusFilter, DEFAULT_LIST_LIMIT};

const WS_PING_INTERVAL: Duration = Duration::from_secs(20);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Embed)]
#[folder = "../../web/dist"]
struct WebAssets;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: DbStore,
    pub room_hub: RoomHub,
    pub csp_header: HeaderValue,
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
    pub name: Option<String>,
    pub role: Option<String>,
    pub color: Option<u8>,
}

#[derive(Debug, Deserialize)]
pub struct ListDocsParams {
    pub q: Option<String>,
    pub status: Option<String>,
    pub tag: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateDocRequest {
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub slug: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateDocMetaRequest {
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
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

pub fn build_app(config: Config, store: DbStore) -> (Router, RoomHub) {
    let room_hub = RoomHub::with_idle_timeout(
        store.clone(),
        config.server.max_doc_bytes,
        Duration::from_secs(config.server.idle_unload_secs),
        config.crdt.clone(),
    );
    let router = build_app_with_hub(config, store, room_hub.clone());
    (router, room_hub)
}

pub fn build_app_with_hub(config: Config, store: DbStore, room_hub: RoomHub) -> Router {
    let csp_header = build_csp_header(&config.app.public_url);
    let state = AppState {
        config: Arc::new(config),
        store,
        room_hub,
        csp_header,
    };

    Router::new()
        .route("/api/v1/health", get(health_handler))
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
        .route("/api/v1/docs/{id_or_slug}/ws", get(doc_ws_handler))
        .fallback(spa_static_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_middleware,
        ))
        .with_state(state)
}

fn error_response(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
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

fn server_error_to_response(err: ServerError) -> Response {
    match err {
        ServerError::InvalidInput { code, message } => {
            error_response(StatusCode::BAD_REQUEST, code, message)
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

async fn security_headers_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, state.csp_header.clone());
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

    let status = match params.status.as_deref() {
        Some(raw) => match DocStatusFilter::parse(raw) {
            Ok(parsed) => parsed,
            Err(err) => return server_error_to_response(err),
        },
        None => DocStatusFilter::All,
    };

    let query = DocListQuery {
        q: params.q,
        status,
        tag: params.tag,
        limit: params.limit.unwrap_or(DEFAULT_LIST_LIMIT),
        offset: params.offset.unwrap_or(0),
    };

    match state.store.list_docs(&query).await {
        Ok(page) => (StatusCode::OK, Json(ApiEnvelope { data: page })).into_response(),
        Err(err) => server_error_to_response(err),
    }
}

async fn create_doc_handler(State(state): State<AppState>, body: Bytes) -> Response {
    let req: CreateDocRequest = if body.is_empty() {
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

    let input = CreateDocInput {
        title: req.title,
        tags: req.tags,
        slug: req.slug,
        owner_id: None,
    };

    match state.store.create_doc(input).await {
        Ok(doc) => (StatusCode::CREATED, Json(ApiEnvelope { data: doc })).into_response(),
        Err(err) => server_error_to_response(err),
    }
}

async fn get_doc_handler(
    State(state): State<AppState>,
    Path(id_or_slug): Path<String>,
) -> Response {
    let found = if let Ok(uuid) = Uuid::parse_str(&id_or_slug) {
        state.store.get_doc_by_id(uuid).await
    } else {
        state.store.get_doc_by_slug(&id_or_slug).await
    };

    match found {
        Ok(Some(doc)) => (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response(),
        Ok(None) => server_error_to_response(ServerError::DocNotFound(id_or_slug)),
        Err(err) => server_error_to_response(err),
    }
}

async fn update_doc_handler(
    State(state): State<AppState>,
    Path(id_raw): Path<String>,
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

    match state.store.update_doc_meta(id, body.title, body.tags).await {
        Ok(doc) => {
            state
                .room_hub
                .broadcast_doc_event(
                    doc.id,
                    serde_json::json!({
                        "type": "doc.updated",
                        "data": doc
                    }),
                )
                .await;
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn trash_doc_handler(State(state): State<AppState>, Path(id_raw): Path<String>) -> Response {
    let Ok(id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    match state.store.trash_doc(id).await {
        Ok(doc) => {
            state.room_hub.notify_doc_trashed(doc.id).await;
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn restore_doc_handler(
    State(state): State<AppState>,
    Path(id_raw): Path<String>,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id_raw) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_DOC_ID",
            format!("expected UUID document id, got '{id_raw}'"),
        );
    };

    match state.store.restore_doc(id).await {
        Ok(doc) => {
            state
                .room_hub
                .broadcast_doc_event(
                    doc.id,
                    serde_json::json!({
                        "type": "doc.updated",
                        "data": doc
                    }),
                )
                .await;
            (StatusCode::OK, Json(ApiEnvelope { data: doc })).into_response()
        }
        Err(err) => server_error_to_response(err),
    }
}

async fn doc_ws_handler(
    Path(id_or_slug): Path<String>,
    query_res: Result<Query<WsConnectQuery>, QueryRejection>,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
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
            Ok(Some(found)) if found.trashed_at.is_some() => {
                return server_error_to_response(ServerError::DocTrashed(id_or_slug));
            }
            Ok(Some(found)) => found,
            Ok(None) => return server_error_to_response(ServerError::DocNotFound(id_or_slug)),
            Err(err) => return server_error_to_response(err),
        }
    } else {
        match state.store.get_or_create_doc_by_slug(&id_or_slug).await {
            Ok(found) => found,
            Err(err) => return server_error_to_response(err),
        }
    };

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
    let identity = PeerIdentity {
        actor_key,
        display_name,
        color_index,
        role,
    };

    let max_msg = state.config.server.max_ws_message_bytes;
    let max_frame = max_msg.min(256 * 1024);
    let room_hub = state.room_hub.clone();
    let canonical_doc_id = doc.id;

    ws.max_message_size(max_msg)
        .max_frame_size(max_frame)
        .on_upgrade(move |socket| run_peer_ws_loop(socket, room_hub, canonical_doc_id, identity))
}

async fn run_peer_ws_loop(
    mut socket: WebSocket,
    room_hub: RoomHub,
    doc_id: Uuid,
    identity: PeerIdentity,
) {
    let (room, mut reg) = match room_hub.join_room(doc_id, identity).await {
        Ok(joined) => joined,
        Err(ServerError::DocTrashed(_)) => {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 4410,
                    reason: "document trashed".into(),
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
                    if socket.send(Message::Binary(frame.into())).await.is_err() {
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
                        if socket.send(Message::Binary(frame.into())).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        break;
                    }
                }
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

async fn spa_static_handler(uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');

    if raw_path.starts_with("api/") || raw_path == "api" {
        return error_response(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("unknown API route '{}'", uri.path()),
        );
    }

    let lookup = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(asset) = WebAssets::get(lookup) {
        let mime = content_type_for_path(lookup);
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, HeaderValue::from_static(mime))],
            asset.data.into_owned(),
        )
            .into_response();
    }

    // SPA client-router fallback for extensionless paths such as /d/{slug}.
    let last_segment = lookup.rsplit('/').next().unwrap_or(lookup);
    if !last_segment.contains('.') {
        if let Some(index) = WebAssets::get("index.html") {
            return (
                StatusCode::OK,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                )],
                index.data.into_owned(),
            )
                .into_response();
        }
    }

    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

fn content_type_for_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json; charset=utf-8",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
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
