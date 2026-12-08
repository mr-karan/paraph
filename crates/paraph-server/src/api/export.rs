use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use loro::{LoroDoc, VersionVector};
use paraph_core::{
    apply_raw_markdown_edit_with_anchors, project_markdown, CoreError, MarkdownDiffStats,
    MarkdownExportMode, Role, VerifiedActor, WriteMode,
};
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
use crate::export::{
    bundle_documents, critic_markdown, from_snapshot, persisted_doc, safe_filename,
};
use crate::rooms::protocol::{
    decode_inbound_frame, encode_sync_step1, encode_sync_update, AuthStatusPayload,
    InboundWireFrame, MSG_AUTH_STATUS, MSG_SYNC, SYNC_FULL_RESET,
};
use crate::rooms::{DocRoomHandle, PeerIdentity, RegisteredPeer};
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
            // A public demo serves exports to anonymous guests; an audit row per GET would let
            // one client grow the database past the demo's storage budget.
            if !state.config.demo.enabled {
                record_audit(
                    &state.store,
                    &ctx,
                    actor,
                    link,
                    anon,
                    Some(id),
                    "doc.exported",
                    json!({ "format": format }),
                )
                .await;
            }
            response
        }
        Err(DownloadError::Server(err)) => server_error_to_response(err),
        Err(DownloadError::TooLarge) => error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ZIP_TOO_LARGE",
            format!("ZIP export must be at most {MAX_ZIP_BYTES} bytes and contain at most {MAX_ATTACHMENTS} attachments"),
        ),
        Err(DownloadError::CommentsTooLarge) => error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "COMMENTS_TOO_LARGE",
            "Comment threads exceed the export size limit",
        ),
        Err(DownloadError::Busy) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "ZIP_EXPORT_BUSY",
            "all ZIP export slots are busy. Try again shortly",
        ),
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ImportMode {
    #[default]
    Edit,
    Suggest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MarkdownImport {
    markdown: String,
    #[serde(default)]
    mode: ImportMode,
}

pub(super) async fn import_markdown(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<MarkdownImport>, JsonRejection>,
) -> Response {
    let Json(body) = match body {
        Ok(body) => body,
        Err(err) => {
            return if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                markdown_too_large(if state.config.demo.enabled {
                    "The demo import request must be at most 128 KiB"
                } else {
                    "The JSON request for a Markdown revision must be at most 4 MiB"
                })
            } else {
                error_response(err.status(), "INVALID_MARKDOWN_IMPORT", err.body_text())
            };
        }
    };
    let required_role = match body.mode {
        ImportMode::Edit => Role::Edit,
        ImportMode::Suggest => Role::Suggest,
    };
    let (doc, access) =
        match load_doc_and_authorize(&state, &headers, &ctx, id, required_role).await {
            Ok(value) => value,
            Err(err) => return server_error_to_response(err),
        };
    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(id.to_string()));
    }

    if body.markdown.len() > 2 * 1024 * 1024 {
        return markdown_too_large("A Markdown revision must be at most 2 MiB");
    }

    let identity = peer_identity(&ctx, &access, access.role);
    let mode = match body.mode {
        ImportMode::Edit => WriteMode::DirectEdit,
        ImportMode::Suggest => WriteMode::AsSuggestion {
            sug_id: Uuid::now_v7().to_string(),
            now_ms: (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64,
        },
    };
    let actor = VerifiedActor {
        actor_key: identity.actor_key.clone(),
        display_name: identity.display_name.clone(),
        role: identity.role,
    };

    let anchors = match state.store.markdown_comment_anchors(id, &mode).await {
        Ok(anchors) => anchors,
        Err(err) => return server_error_to_response(err),
    };

    // Finish the peer cleanup and audit if the HTTP caller disconnects during the import.
    let result = tokio::spawn(async move {
        let (room, mut peer) = match tokio::time::timeout(
            ROOM_TIMEOUT,
            state.room_hub.join_room(id, identity.clone()),
        )
        .await
        {
            Ok(Ok(joined)) => joined,
            Ok(Err(err)) => return server_error_to_response(err),
            Err(_) => return room_timeout_response(),
        };

        let mut submitted = None;
        let result = tokio::time::timeout(
            ROOM_TIMEOUT,
            import_into_room(
                &room,
                &mut peer,
                body.markdown,
                mode,
                actor,
                anchors,
                &mut submitted,
            ),
        )
        .await;
        let conn_id = peer.conn_id;
        drop(peer);

        let mode = match body.mode {
            ImportMode::Edit => "edit",
            ImportMode::Suggest => "suggest",
        };
        let (response, metadata) = match (result, submitted) {
            (Ok(Ok(stats)), _) => (
                Json(json!({ "data": stats })).into_response(),
                Some(json!({ "mode": mode, "stats": stats })),
            ),
            (_, Some(stats)) => (
                error_response(
                    StatusCode::CONFLICT,
                    "MARKDOWN_IMPORT_UNCONFIRMED",
                    "The revision may already be applied. Check the document before retrying.",
                ),
                Some(json!({ "mode": mode, "stats": stats, "outcome": "unconfirmed" })),
            ),
            (Ok(Err(err)), None) => (err.into_response(), None),
            (Err(_), None) => (room_timeout_response(), None),
        };
        if let Some(metadata) = metadata {
            record_audit(
                &state.store,
                &ctx,
                identity.user_id,
                identity.link_id,
                identity.anon_id,
                Some(id),
                "doc.imported_markdown",
                metadata,
            )
            .await;
        }
        let _ = tokio::time::timeout(ROOM_TIMEOUT, room.leave(conn_id)).await;
        response
    })
    .await;
    result.unwrap_or_else(|err| server_error_to_response(import_join_error(err)))
}

const ROOM_TIMEOUT: Duration = Duration::from_secs(10);

fn markdown_too_large(message: &'static str) -> Response {
    error_response(StatusCode::PAYLOAD_TOO_LARGE, "MARKDOWN_TOO_LARGE", message)
}

fn room_timeout_response() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "MARKDOWN_IMPORT_TIMEOUT",
        "The document room did not respond in time",
    )
}

fn import_join_error(err: tokio::task::JoinError) -> ServerError {
    ServerError::Storage(format!("prepare Markdown import: {err}"))
}

enum ImportError {
    Server(ServerError),
    Conflict,
    Close(u16),
}

impl From<ServerError> for ImportError {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

impl IntoResponse for ImportError {
    fn into_response(self) -> Response {
        match self {
            Self::Server(err) => server_error_to_response(err),
            Self::Close(1009) => error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "DOC_TOO_LARGE",
                "The Markdown revision exceeds the document size limit",
            ),
            Self::Close(4401 | 4410) => error_response(
                StatusCode::FORBIDDEN,
                "DOCUMENT_ACCESS_CHANGED",
                "Document access changed during import",
            ),
            Self::Conflict | Self::Close(_) => error_response(
                StatusCode::CONFLICT,
                "MARKDOWN_IMPORT_CONFLICT",
                "The document room could not apply the revision. Try again",
            ),
        }
    }
}

async fn import_into_room(
    room: &DocRoomHandle,
    peer: &mut RegisteredPeer,
    markdown: String,
    mode: WriteMode,
    actor: VerifiedActor,
    anchors: std::collections::BTreeSet<String>,
    submitted: &mut Option<MarkdownDiffStats>,
) -> Result<MarkdownDiffStats, ImportError> {
    request_snapshot(room, peer.conn_id).await;
    let (epoch, snapshot) = receive_import_snapshot(peer).await?;
    let (stats, delta) = tokio::task::spawn_blocking(move || {
        let doc = from_snapshot(&snapshot)?;
        let peer_id = doc.peer_id();
        let before = doc.oplog_vv();
        let (send, mut updates) = mpsc::unbounded_channel();
        let subscription =
            doc.subscribe_local_update(Box::new(move |bytes| send.send(bytes.clone()).is_ok()));
        let edit = apply_raw_markdown_edit_with_anchors(&doc, &markdown, mode, &actor, &anchors);
        let stats = edit.map_err(|err| ServerError::InvalidInput {
            code: "INVALID_MARKDOWN_REVISION",
            message: err.to_string(),
        })?;
        doc.commit();
        drop(subscription);
        let after = doc.oplog_vv();
        let delta = if let Ok(update) = updates.try_recv() {
            // A structural edit may commit more than once. Bundle all changes into one room frame.
            let update = if updates.try_recv().is_ok() {
                doc.export(loro::ExportMode::updates(&before))
                    .map_err(CoreError::Encode)?
            } else {
                update
            };
            Some((peer_id, after, update))
        } else {
            None
        };
        Ok::<_, ServerError>((stats, delta))
    })
    .await
    .map_err(import_join_error)??;

    if let Some((peer_id, after, update)) = delta {
        room.handle_inbound(peer.conn_id, encode_sync_update(epoch, &update))
            .await;
        *submitted = Some(stats.clone());
        // Room commands are ordered, and updates are broadcast only to other peers.
        // A second snapshot lets the importing peer confirm that the actor accepted the delta.
        request_snapshot(room, peer.conn_id).await;
        let (_, snapshot) = receive_import_snapshot(peer).await?;
        let meta = LoroDoc::decode_import_blob_meta(&snapshot, true)
            .map_err(|err| ServerError::from(CoreError::Loro(err)))?;
        if meta.partial_end_vv.get(&peer_id) < after.get(&peer_id) {
            return Err(ImportError::Conflict);
        }
    }

    Ok(stats)
}

async fn receive_import_snapshot(peer: &mut RegisteredPeer) -> Result<(u64, Vec<u8>), ImportError> {
    loop {
        tokio::select! {
            biased;
            closed = &mut peer.close_rx => {
                return Err(closed.map_or(ImportError::Conflict, |(code, _)| ImportError::Close(code)));
            }
            frame = peer.outbound_rx.recv() => {
                let frame = frame.ok_or(ImportError::Conflict)?;
                if let Some(snapshot) = snapshot_frame(&frame) {
                    return Ok(snapshot);
                }
                if frame.starts_with(&[MSG_AUTH_STATUS, 0])
                    && serde_json::from_slice::<AuthStatusPayload>(&frame[2..])
                    .is_ok_and(|status| status.error_code.is_some())
                {
                    return Err(ImportError::Conflict);
                }
            }
        }
    }
}

enum DownloadError {
    Server(ServerError),
    TooLarge,
    Busy,
    CommentsTooLarge,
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

pub(super) async fn export_document(
    state: &AppState,
    ctx: &RequestContext,
    doc_id: Uuid,
    access: &EffectiveDocAccess,
) -> Result<LoroDoc, ServerError> {
    Ok(match room_snapshot(state, ctx, doc_id, access).await? {
        Some((_, snapshot)) => tokio::task::spawn_blocking(move || from_snapshot(&snapshot))
            .await
            .map_err(join_error)??,
        None => {
            // The peer can also disconnect after a concurrent ACL change.
            if !access.dev_open_access {
                let current = state
                    .store
                    .evaluate_peer_role(
                        doc_id,
                        access.user.as_ref().map(|user| user.id),
                        ctx.session_token_hash.as_deref(),
                        access.grant_token_hash.as_deref(),
                    )
                    .await?;
                if current.is_none() {
                    return Err(ServerError::Unauthorized {
                        code: "UNAUTHORIZED",
                        message: "document access has been revoked or expired".into(),
                    });
                }
            } else {
                let current = state
                    .store
                    .get_doc_by_id(doc_id)
                    .await?
                    .ok_or_else(|| ServerError::DocNotFound(doc_id.to_string()))?;
                if current.trashed_at.is_some() {
                    return Err(ServerError::DocTrashed(doc_id.to_string()));
                }
            }
            tracing::warn!(doc_id = %doc_id, "exporting persisted document after the room became unavailable");
            persisted_doc(&state.store, doc_id).await?
        }
    })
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
    let document = export_document(state, ctx, doc.id, &access).await?;
    let threads = if matches!(format, Format::Critic | Format::Zip) {
        state
            .store
            .export_comment_threads(doc.id, MAX_ZIP_BYTES as usize)
            .await?
            .ok_or(if matches!(format, Format::Zip) {
                DownloadError::TooLarge
            } else {
                DownloadError::CommentsTooLarge
            })?
    } else {
        Vec::new()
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
        let data_dir = state.config.storage_data_dir();
        let (zip, permit) = tokio::task::spawn_blocking(move || {
            let entries = bundle_documents(&document, &threads)?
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
        let suffix = if matches!(format, Format::Critic) {
            ".critic.md"
        } else {
            ".md"
        };
        let markdown = tokio::task::spawn_blocking(move || {
            if matches!(format, Format::Critic) {
                critic_markdown(&document, &threads)
            } else {
                Ok(project_markdown(&document, MarkdownExportMode::AcceptedBaseline)?.markdown)
            }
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

fn peer_identity(ctx: &RequestContext, access: &EffectiveDocAccess, role: Role) -> PeerIdentity {
    PeerIdentity {
        user_id: access.user.as_ref().map(|user| user.id),
        link_id: access.link_id,
        grant_token_hash: access.grant_token_hash.clone(),
        api_token_hash: ctx.api_token.as_ref().map(|token| token.hash.clone()),
        session_token_hash: ctx.session_token_hash.clone(),
        anon_id: access.anon_id.clone(),
        link_expires_at: access.link_expires_at,
        session_expires_at: ctx.session_expires_at,
        actor_key: access.actor_key.clone(),
        display_name: access.display_name.clone(),
        avatar_url: access.avatar_url.clone(),
        color_index: access.color_index,
        role,
        ip_addr: ctx.ip_addr.clone(),
        user_agent: ctx.user_agent.clone(),
        dev_open_access: access.dev_open_access,
    }
}

async fn room_snapshot(
    state: &AppState,
    ctx: &RequestContext,
    doc_id: Uuid,
    access: &EffectiveDocAccess,
) -> Result<Option<(u64, Vec<u8>)>, ServerError> {
    let identity = peer_identity(ctx, access, Role::View);
    let hub = state.room_hub.clone();
    // Keep the temporary peer's cleanup running even if the HTTP client disconnects.
    tokio::spawn(async move {
        let (room, mut peer) =
            match tokio::time::timeout(ROOM_TIMEOUT, hub.join_room(doc_id, identity)).await {
                Ok(Ok(joined)) => joined,
                Ok(Err(ServerError::Protocol(_))) | Err(_) => return Ok(None),
                Ok(Err(err)) => return Err(err),
            };
        let result = tokio::time::timeout(ROOM_TIMEOUT, async {
            request_snapshot(&room, peer.conn_id).await;
            while let Some(frame) = peer.outbound_rx.recv().await {
                if let Some(snapshot) = snapshot_frame(&frame) {
                    return Some(snapshot);
                }
            }
            None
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

async fn request_snapshot(room: &DocRoomHandle, conn_id: u64) {
    // An empty version vector requests the whole snapshot, including buffered edits.
    let request = encode_sync_step1(0, 0, false, &VersionVector::default().encode());
    room.handle_inbound(conn_id, request).await;
}

fn snapshot_frame(frame: &[u8]) -> Option<(u64, Vec<u8>)> {
    if frame.starts_with(&[MSG_SYNC, SYNC_FULL_RESET]) {
        let epoch = u64::from_be_bytes(frame.get(2..10)?.try_into().ok()?);
        return Some((epoch, frame.get(18..)?.to_vec()));
    }
    if let Ok(InboundWireFrame::SyncStep2 {
        snapshot_epoch,
        loro_bytes,
    }) = decode_inbound_frame(frame)
    {
        return Some((snapshot_epoch, loro_bytes.to_vec()));
    }
    None
}
