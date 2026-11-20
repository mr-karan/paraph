use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use paraph_core::Role;
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::rooms::{PeerIdentity, RoomHub};

const WS_PING_INTERVAL: Duration = Duration::from_secs(20);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Embed)]
#[folder = "../../web/dist"]
struct WebAssets;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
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
}

#[derive(Debug, Deserialize)]
pub struct WsConnectQuery {
    pub name: Option<String>,
    pub role: Option<String>,
    pub color: Option<u8>,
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

pub fn build_app(config: Config) -> Router {
    let room_hub = RoomHub::with_idle_timeout(
        config.server.max_doc_bytes,
        Duration::from_secs(config.server.idle_unload_secs),
    );
    build_app_with_hub(config, room_hub)
}

pub fn build_app_with_hub(config: Config, room_hub: RoomHub) -> Router {
    let csp_header = build_csp_header(&config.app.public_url);
    let state = AppState {
        config: Arc::new(config),
        room_hub,
        csp_header,
    };

    Router::new()
        .route("/api/v1/health", get(health_handler))
        .route("/api/v1/docs/{doc_id}/ws", get(doc_ws_handler))
        .fallback(spa_static_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_middleware,
        ))
        .with_state(state)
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

async fn health_handler() -> Json<ApiEnvelope<HealthResponse>> {
    Json(ApiEnvelope {
        data: HealthResponse {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
        },
    })
}

async fn doc_ws_handler(
    Path(doc_id): Path<String>,
    Query(query): Query<WsConnectQuery>,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if doc_id.is_empty() || doc_id.len() > 128 {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: "INVALID_DOC_ID",
                    message: "document id must be 1..=128 characters".to_owned(),
                },
            }),
        )
            .into_response();
    }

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

    ws.max_message_size(max_msg)
        .max_frame_size(max_frame)
        .on_upgrade(move |socket| run_peer_ws_loop(socket, room_hub, doc_id, identity))
}

async fn run_peer_ws_loop(
    mut socket: WebSocket,
    room_hub: RoomHub,
    doc_id: String,
    identity: PeerIdentity,
) {
    let Some((room, mut reg)) = room_hub.join_room(&doc_id, identity).await else {
        let _ = socket.send(Message::Close(None)).await;
        return;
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
        return (
            StatusCode::NOT_FOUND,
            Json(ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: "NOT_FOUND",
                    message: format!("unknown API route '{}'", uri.path()),
                },
            }),
        )
            .into_response();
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
