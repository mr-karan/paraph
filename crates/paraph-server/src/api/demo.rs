use super::*;
use crate::auth::rate_limit::Reservation;
use axum::extract::MatchedPath;
use axum::RequestExt;

#[derive(Deserialize)]
struct DocumentPath {
    id: Uuid,
}

pub(super) async fn reserve(
    state: &AppState,
    req: &mut Request,
    ctx: &RequestContext,
) -> Result<Option<Reservation>, (StatusCode, &'static str, &'static str)> {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .and_then(|p| p.as_str().strip_prefix("/api/v1/"));
    let (quota, per_doc) = match (req.method().as_str(), route.unwrap_or_default()) {
        ("POST", "auth/guest") => {
            let ip = ctx.ip_addr.as_deref().and_then(|ip| ip.parse().ok());
            return state
                .guest_signins
                .reserve(ip, &state.config.demo)
                .map(Some)
                .ok_or((
                    StatusCode::TOO_MANY_REQUESTS,
                    "RATE_LIMITED",
                    "Too many guest sign-ins. Try again later.",
                ));
        }
        ("POST", "docs") => (&state.guest_docs, false),
        ("POST", "folders") => (&state.guest_folders, false),
        ("POST", "docs/{id}/import-markdown") => (&state.guest_imports, false),
        (
            "POST",
            "docs/{id}/versions" | "docs/{id}/versions/{ver_id}/restore" | "docs/{id}/approvals",
        ) => (&state.guest_versions, true),
        ("POST", "docs/{id}/comments" | "docs/{id}/comments/{comment_id}/messages")
        | ("PATCH", "docs/{id}/comments/{comment_id}/messages/{message_id}") => {
            (&state.guest_comments, true)
        }
        _ => return Ok(None),
    };
    let Some(user) = &ctx.session_user else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Sign in to the demo first.",
        ));
    };
    let doc = if per_doc {
        let Path(path) = req
            .extract_parts::<Path<DocumentPath>>()
            .await
            .map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    "INVALID_PATH",
                    "Expected a document UUID.",
                )
            })?;
        Some(path.id)
    } else {
        None
    };
    quota.reserve(user.id, doc).map(Some).ok_or((
        StatusCode::TOO_MANY_REQUESTS,
        "DEMO_QUOTA",
        "Demo quota reached. Try again after the reset.",
    ))
}
