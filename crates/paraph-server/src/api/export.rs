use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use loro::VersionVector;
use paraph_core::{project_markdown, MarkdownExportMode, Role};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio_stream::{wrappers::ReceiverStream, StreamExt};
use uuid::Uuid;

use super::{
    error_response, load_doc_and_authorize, record_audit, server_error_to_response, AppState,
};
use crate::auth::{EffectiveDocAccess, RequestContext};
use crate::error::ServerError;
use crate::export::zip::{Zip, ZipError, MAX_ATTACHMENTS, MAX_ZIP_BYTES};
use crate::export::{bundle_documents, from_snapshot, persisted_doc, safe_filename};
use crate::rooms::protocol::{
    decode_inbound_frame, encode_sync_step1, InboundWireFrame, MSG_SYNC, SYNC_FULL_RESET,
};
use crate::rooms::{PeerIdentity, RegisteredPeer};
use crate::store::DocRecord;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Md,
    Critic,
    Zip,
}

#[derive(Deserialize)]
pub(super) struct ExportQuery {
    #[serde(default)]
    format: Format,
}

pub(super) async fn download(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    query: Result<Query<ExportQuery>, QueryRejection>,
) -> Response {
    let (doc, access) = match load_doc_and_authorize(&state, &headers, &ctx, id, Role::View).await {
        Ok(value) => value,
        Err(err) => return server_error_to_response(err),
    };
    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(id.to_string()));
    }
    let Ok(Query(ExportQuery { format })) = query else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_EXPORT_FORMAT",
            "format must be md, critic, or zip",
        );
    };
    let actor = access.user.as_ref().map(|user| user.id);
    let link = access.link_id;
    let anon = access.anon_id.clone();
    let result = build_download(&state, &ctx, doc, access, format).await;
    match result {
        Ok(response) => {
            let format = match format {
                Format::Md => "md",
                Format::Critic => "critic",
                Format::Zip => "zip",
            };
            record_audit(
                &state.store,
                actor,
                link,
                anon,
                ctx.ip_addr,
                ctx.user_agent,
                Some(id),
                "doc.exported",
                json!({ "format": format }),
            )
            .await;
            response
        }
        Err(DownloadError::Server(err)) => server_error_to_response(err),
        Err(DownloadError::TooLarge) => error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ZIP_TOO_LARGE",
            format!("ZIP export must be at most {MAX_ZIP_BYTES} bytes and contain at most {MAX_ATTACHMENTS} attachments"),
        ),
        Err(DownloadError::Busy) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "ZIP_EXPORT_BUSY",
            "all ZIP export slots are busy. Try again shortly",
        ),
    }
}

enum DownloadError {
    Server(ServerError),
    TooLarge,
    Busy,
}

impl From<ServerError> for DownloadError {
    fn from(err: ServerError) -> Self {
        Self::Server(err)
    }
}

impl From<ZipError> for DownloadError {
    fn from(err: ZipError) -> Self {
        match err {
            ZipError::TooLarge => Self::TooLarge,
            ZipError::Io(err) => {
                ServerError::Storage(format!("prepare review bundle: {err}")).into()
            }
        }
    }
}

async fn build_download(
    state: &AppState,
    ctx: &RequestContext,
    doc: DocRecord,
    access: EffectiveDocAccess,
    format: Format,
) -> Result<Response, DownloadError> {
    let permit = if matches!(format, Format::Zip) {
        let permit = tokio::time::timeout(
            Duration::from_millis(250),
            state.zip_exports.clone().acquire_owned(),
        )
        .await
        .map_err(|_| DownloadError::Busy)?
        .map_err(|_| DownloadError::Busy)?;
        Some(permit)
    } else {
        None
    };
    let document = match room_snapshot(state, ctx, doc.id, &access).await? {
        Some(snapshot) => tokio::task::spawn_blocking(move || from_snapshot(&snapshot))
            .await
            .map_err(join_error)??,
        None => {
            // The peer can also disconnect after a concurrent ACL change.
            if !access.dev_open_access {
                let current = state
                    .store
                    .evaluate_peer_role(
                        doc.id,
                        access.user.as_ref().map(|user| user.id),
                        ctx.session_token_hash.as_deref(),
                        access.grant_token_hash.as_deref(),
                    )
                    .await?;
                if current.is_none() {
                    return Err(ServerError::Unauthorized {
                        code: "UNAUTHORIZED",
                        message: "document access has been revoked or expired".into(),
                    }
                    .into());
                }
            } else {
                let current = state
                    .store
                    .get_doc_by_id(doc.id)
                    .await?
                    .ok_or_else(|| ServerError::DocNotFound(doc.id.to_string()))?;
                if current.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(doc.id.to_string()).into());
                }
            }
            tracing::warn!(doc_id = %doc.id, "exporting persisted document after the room became unavailable");
            persisted_doc(&state.store, doc.id).await?
        }
    };

    let slug = safe_filename(&doc.slug);
    let (filename, mime, length, body) = if let Some(permit) = permit {
        let attachments = state
            .store
            .list_attachments(doc.id, MAX_ATTACHMENTS + 1)
            .await?;
        if attachments.len() as i64 > MAX_ATTACHMENTS {
            return Err(DownloadError::TooLarge);
        }
        let threads = state
            .store
            .export_comment_threads(doc.id, MAX_ZIP_BYTES as usize)
            .await?
            .ok_or(DownloadError::TooLarge)?;
        let data_dir = state.config.storage_data_dir();
        let (zip, permit) = tokio::task::spawn_blocking(move || {
            let entries = bundle_documents(&document)?
                .into_iter()
                .chain([("threads.json", Zip::encode_json(&threads)?)]);
            Ok::<_, DownloadError>((Zip::prepare(entries, attachments, &data_dir)?, permit))
        })
        .await
        .map_err(join_error)??;
        let length = zip.len();
        (
            format!("{slug}.zip"),
            "application/zip",
            length,
            zip_body(zip, permit),
        )
    } else {
        let (mode, suffix) = if matches!(format, Format::Critic) {
            (MarkdownExportMode::CriticMarkup, ".critic.md")
        } else {
            (MarkdownExportMode::AcceptedBaseline, ".md")
        };
        let markdown = tokio::task::spawn_blocking(move || {
            project_markdown(&document, mode)
                .map(|projection| projection.markdown)
                .map_err(ServerError::from)
        })
        .await
        .map_err(join_error)??;
        (
            format!("{slug}{suffix}"),
            "text/markdown; charset=utf-8",
            markdown.len() as u64,
            Body::from(markdown),
        )
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"{filename}\""),
            ),
            (header::CONTENT_LENGTH, &length.to_string()),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body,
    )
        .into_response())
}

fn zip_body(zip: Zip, permit: OwnedSemaphorePermit) -> Body {
    let (sender, receiver) = mpsc::channel(2);
    let permit = Arc::new(permit);
    let writer_permit = permit.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = writer_permit;
        let mut writer = ZipBodyWriter(sender);
        if let Err(err) = zip.write(&mut writer) {
            let _ = writer.0.blocking_send(Err(err));
        }
    });
    Body::from_stream(ReceiverStream::new(receiver).map(move |chunk| {
        let _permit = &permit;
        chunk
    }))
}

struct ZipBodyWriter(mpsc::Sender<io::Result<Bytes>>);

impl Write for ZipBodyWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(bytes)))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn join_error(err: tokio::task::JoinError) -> ServerError {
    ServerError::Storage(format!("prepare document export: {err}"))
}

async fn room_snapshot(
    state: &AppState,
    ctx: &RequestContext,
    doc_id: Uuid,
    access: &EffectiveDocAccess,
) -> Result<Option<Vec<u8>>, ServerError> {
    // An empty version vector asks the actor for a complete snapshot, including buffered edits.
    // If the room is unloaded, joining it replays the persisted snapshot and WAL first.
    let identity = PeerIdentity {
        user_id: access.user.as_ref().map(|user| user.id),
        link_id: access.link_id,
        grant_token_hash: access.grant_token_hash.clone(),
        session_token_hash: ctx.session_token_hash.clone(),
        anon_id: access.anon_id.clone(),
        link_expires_at: access.link_expires_at,
        session_expires_at: ctx.session_expires_at,
        actor_key: access.actor_key.clone(),
        display_name: access.display_name.clone(),
        avatar_url: access.avatar_url.clone(),
        color_index: access.color_index,
        role: Role::View,
        ip_addr: ctx.ip_addr.clone(),
        user_agent: ctx.user_agent.clone(),
        dev_open_access: access.dev_open_access,
    };
    let hub = state.room_hub.clone();
    // Keep the temporary peer's cleanup running even if the HTTP client disconnects.
    tokio::spawn(async move {
        let (room, mut peer) =
            match tokio::time::timeout(Duration::from_secs(10), hub.join_room(doc_id, identity))
                .await
            {
                Ok(Ok(joined)) => joined,
                Ok(Err(ServerError::Protocol(_))) | Err(_) => return Ok(None),
                Ok(Err(err)) => return Err(err),
            };
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let request = encode_sync_step1(0, 0, false, &VersionVector::default().encode());
            room.handle_inbound(peer.conn_id, request).await;
            receive_snapshot(&mut peer).await
        })
        .await;
        let conn_id = peer.conn_id;
        drop(peer);
        room.leave(conn_id).await;
        Ok(result.ok().flatten())
    })
    .await
    .map_err(join_error)?
}

async fn receive_snapshot(peer: &mut RegisteredPeer) -> Option<Vec<u8>> {
    while let Some(frame) = peer.outbound_rx.recv().await {
        if frame.starts_with(&[MSG_SYNC, SYNC_FULL_RESET]) {
            if let Some(snapshot) = frame.get(18..) {
                return Some(snapshot.to_vec());
            }
        } else if let Ok(InboundWireFrame::SyncStep2 { loro_bytes, .. }) =
            decode_inbound_frame(&frame)
        {
            return Some(loro_bytes.to_vec());
        }
    }
    None
}
