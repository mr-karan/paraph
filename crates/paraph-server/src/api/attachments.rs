use axum::body::Bytes;
use axum::extract::{Extension, FromRequest, Path, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use paraph_core::Role;
use serde_json::json;
use uuid::Uuid;

use super::{error_response, load_doc_and_authorize, server_error_to_response, AppState};
use crate::auth::RequestContext;
use crate::error::ServerError;
use crate::files::sha256_hex;
use crate::store::attachments::{
    blob_path, lock_blob_shard, sniff_image, write_blob, Attachment, UploadedAttachment,
};
use crate::store::NewAuditLog;

pub(super) async fn upload(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Response {
    let headers = request.headers();
    let (doc, access) = match load_doc_and_authorize(&state, headers, &ctx, id, Role::Edit).await {
        Ok(value) => value,
        Err(err) => return server_error_to_response(err),
    };
    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(id.to_string()));
    }
    let filename = match headers.get("x-filename") {
        Some(value) => match std::str::from_utf8(value.as_bytes()) {
            Ok(value)
                if !value.trim().is_empty()
                    && value.len() <= 255
                    && !value.chars().any(char::is_control) =>
            {
                value.to_owned()
            }
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_FILENAME",
                    "X-Filename must contain 1 to 255 bytes of UTF-8 text",
                )
            }
        },
        None => "image".into(),
    };
    let declared_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    let Some(mime_type) = ["image/png", "image/jpeg", "image/webp", "image/gif"]
        .into_iter()
        .find(|mime| declared_type.is_some_and(|value| value.eq_ignore_ascii_case(mime)))
    else {
        return error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Content-Type must be image/png, image/jpeg, image/webp, or image/gif",
        );
    };
    let bytes = match Bytes::from_request(request, &state).await {
        Ok(bytes) => bytes,
        Err(err) => {
            return if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "ATTACHMENT_TOO_LARGE",
                    format!(
                        "attachment must be at most {} bytes",
                        state.config.storage.max_attachment_bytes
                    ),
                )
            } else {
                error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_ATTACHMENT",
                    "unable to read the upload body",
                )
            };
        }
    };
    if sniff_image(&bytes) != Some(mime_type) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "UNSUPPORTED_MEDIA_TYPE",
            "attachment bytes must match the declared image type",
        );
    }
    let attachment_id = Uuid::now_v7();
    let byte_size = bytes.len() as i64;
    let data_dir = state.config.storage_data_dir();
    // Finish the insert or cleanup even when the HTTP client disconnects.
    match tokio::spawn(async move {
        let write_dir = data_dir.clone();
        let (hash, lock, created) = tokio::task::spawn_blocking(move || {
            let hash = sha256_hex(&bytes);
            let lock = lock_blob_shard(&write_dir, &hash)?;
            let created = write_blob(&write_dir, &hash, &bytes)?;
            Ok::<_, ServerError>((hash, lock, created))
        })
        .await
        .map_err(|err| ServerError::Storage(err.to_string()))??;

        let attachment = Attachment {
            id: sqlx::types::Text(attachment_id),
            doc_id: sqlx::types::Text(id),
            sha256_hex: hash,
            mime_type: mime_type.into(),
            byte_size,
            original_filename: filename,
        };
        let audit = NewAuditLog {
            actor_token_id: ctx.token_id(),
            actor_user_id: access.user.map(|user| user.id),
            actor_link_id: access.link_id,
            actor_anon_id: access.anon_id,
            ip_addr: ctx.ip_addr,
            user_agent: ctx.user_agent,
            doc_id: Some(id),
            action: "attachment.uploaded".into(),
            metadata: json!({
                "attachmentId": attachment_id,
                "sha256Hex": attachment.sha256_hex,
                "mimeType": mime_type,
                "byteSize": byte_size,
            }),
        };
        if let Err(err) = state.store.insert_attachment(&attachment, audit).await {
            if created {
                let hash = &attachment.sha256_hex;
                let cleanup = async {
                    if !state.store.attachment_is_referenced(hash).await? {
                        let path = blob_path(&data_dir, hash)?;
                        std::fs::remove_file(&path)
                            .map_err(|err| ServerError::Storage(err.to_string()))?;
                        if let Some(shard) = path.parent() {
                            let _ = std::fs::remove_dir(shard);
                        }
                    }
                    Ok::<_, ServerError>(())
                };
                if let Err(cleanup_err) = cleanup.await {
                    tracing::error!(error = %cleanup_err, "failed to clean up attachment after upload");
                }
            }
            return Err(err);
        }
        drop(lock);
        Ok(UploadedAttachment::from(attachment))
    })
    .await
    {
        Ok(Ok(attachment)) => (StatusCode::CREATED, Json(attachment)).into_response(),
        Ok(Err(err)) => server_error_to_response(err),
        Err(err) => server_error_to_response(ServerError::Storage(err.to_string())),
    }
}

pub(super) async fn download(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let row = match state.store.get_attachment(id).await {
        Ok(Some(row)) => row,
        Ok(None) if ctx.session_user.is_none() && !state.config.auth.dev_open_access => {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "authentication or a valid share link is required",
            );
        }
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                "ATTACHMENT_NOT_FOUND",
                "attachment was not found",
            )
        }
        Err(err) => return server_error_to_response(err),
    };
    let doc = match load_doc_and_authorize(&state, &headers, &ctx, row.doc_id.0, Role::View).await {
        Ok((doc, _)) => doc,
        Err(err) => return server_error_to_response(err),
    };
    if doc.trashed_at.is_some() {
        return server_error_to_response(ServerError::DocTrashed(doc.id.to_string()));
    }
    let data_dir = state.config.storage_data_dir();
    let mime = row.mime_type.clone();
    match tokio::task::spawn_blocking(move || row.read(&data_dir)).await {
        Ok(Ok(bytes)) => (
            [
                (header::CONTENT_TYPE, mime.as_str()),
                (header::CONTENT_SECURITY_POLICY, "sandbox"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (
                    header::CACHE_CONTROL,
                    "private, max-age=31536000, immutable",
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(err)) => server_error_to_response(err),
        Err(err) => server_error_to_response(ServerError::Storage(err.to_string())),
    }
}
