use super::versions::HistoryApiError;
use super::*;
use crate::store::{
    teams::{invalid, missing},
    tokens::CreateToken,
};
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/tokens", get(list).post(create))
        .route("/api/v1/tokens/{id}", delete(revoke))
}
pub(super) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/tokens", get(admin_list))
        .route("/api/v1/admin/tokens/{id}", delete(revoke))
}
pub(crate) fn endpoint(state: &AppState) -> String {
    format!("{}/mcp", state.config.app.public_url.trim_end_matches('/'))
}
type Reply = Result<Response, HistoryApiError>;
fn forbidden(code: &'static str, message: &str) -> ServerError {
    ServerError::Forbidden {
        code,
        message: message.into(),
    }
}
fn manage(ctx: &RequestContext) -> Result<(), ServerError> {
    if ctx.api_token.as_ref().is_some_and(|t| !t.allow_admin) {
        return Err(forbidden(
            "TOKEN_SELF_MINT_FORBIDDEN",
            "API token cannot manage tokens",
        ));
    }
    Ok(())
}
async fn list(State(s): State<AppState>, Extension(ctx): Extension<RequestContext>) -> Reply {
    let user = require_authenticated_user(&ctx, &s.config, &s.store).await?;
    let items = s
        .store
        .token_records(Some(user.id), None, true)
        .await?
        .into_iter()
        .map(|r| r.token)
        .collect::<Vec<_>>();
    Ok(Json(json!({"data":{"items":items,"mcpEndpointUrl":endpoint(&s)}})).into_response())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    user_id: Option<Uuid>,
    #[serde(default)]
    include_revoked: bool,
}
async fn admin_list(State(s): State<AppState>, Query(q): Query<Filter>) -> Reply {
    let items = s
        .store
        .token_records(q.user_id, None, q.include_revoked)
        .await?;
    Ok(Json(json!({"data":{"items":items,"mcpEndpointUrl":endpoint(&s)}})).into_response())
}
async fn create(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    payload: Result<Json<CreateToken>, JsonRejection>,
) -> Reply {
    manage(&ctx)?;
    let req = versions::payload(payload)?;
    let user = require_authenticated_user(&ctx, &s.config, &s.store).await?;
    if !(1..=80).contains(&req.name.trim().chars().count())
        || req.name.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        || req
            .expires_in_days
            .is_some_and(|n| !(1..=3650).contains(&n))
    {
        return Err(invalid(
            "INVALID_API_TOKEN_INPUT",
            "expected a name of 1 to 80 characters without control or bidirectional formatting characters and expiry of 1 to 3650 days",
        )
        .into());
    }
    match (
        req.scope_type.as_deref().unwrap_or("all"),
        req.scope_team_id,
        req.scope_doc_id,
    ) {
        ("all", None, None) => {}
        ("team", Some(team), None) => {
            if s.store
                .teams(user.id, "", !user.is_instance_admin, Some(team))
                .await?
                .is_empty()
            {
                return Err(crate::auth::tokens::scope_denied("team").into());
            }
        }
        ("doc", None, Some(doc)) => {
            load_doc_and_authorize(&s, &headers, &ctx, doc, Role::View).await?;
        }
        _ => return Err(invalid("INVALID_TOKEN_SCOPE", "scope type and target must match").into()),
    }
    if req.allow_admin
        && (!user.is_instance_admin
            || req.role_ceiling != Role::Owner
            || req.scope_type.as_deref().unwrap_or("all") != "all")
    {
        return Err(forbidden(
            "ADMIN_REQUIRED",
            "admin tokens require an instance administrator, owner ceiling and all scope",
        )
        .into());
    }
    let raw = crate::auth::tokens::generate_api_token();
    let token = s.store.insert_token(user.id, &req, &raw).await?;
    record_audit(
        &s.store,
        &ctx,
        Some(user.id),
        None,
        None,
        None,
        "token.created",
        json!({"tokenId":token.id}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({"data":{"token":token,"rawToken":raw,"mcpEndpointUrl":endpoint(&s)}})),
    )
        .into_response())
}
async fn revoke(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<Uuid>,
) -> Reply {
    manage(&ctx)?;
    let user = require_authenticated_user(&ctx, &s.config, &s.store).await?;
    let hash = s
        .store
        .revoke_token(key, (!user.is_instance_admin).then_some(user.id))
        .await?
        .ok_or_else(missing)?;
    s.room_hub.notify_session_revoked(&hash).await;
    record_audit(
        &s.store,
        &ctx,
        Some(user.id),
        None,
        None,
        None,
        "token.revoked",
        json!({"tokenId":key}),
    )
    .await;
    Ok(Json(json!({"data":{"revoked":true}})).into_response())
}
