use super::versions::HistoryApiError;
use super::{
    error_response, load_doc_and_authorize, record_audit, require_authenticated_user, ApiEnvelope,
    AppState,
};
use crate::store::teams::{invalid, missing, GrantChange, TeamChange, TeamInput};
use crate::{auth::RequestContext, error::ServerError};
use axum::{
    extract::{Extension, Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};
use paraph_core::Role;
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use uuid::Uuid;

type Reply = Result<Json<ApiEnvelope<JsonValue>>, HistoryApiError>;
fn data(value: JsonValue) -> Json<ApiEnvelope<JsonValue>> {
    Json(ApiEnvelope { data: value })
}

pub(super) fn routes(state: AppState) -> Router<AppState> {
    let admin = Router::new()
        .merge(super::tokens::admin_routes())
        .merge(super::webhooks::routes())
        .route(
            "/api/v1/admin/audit-logs",
            get(super::acl::admin_audit_logs_handler),
        )
        .route("/api/v1/admin/overview", get(overview))
        .route("/api/v1/admin/users", get(users))
        .route("/api/v1/admin/users/{id}", patch(set_admin))
        .route("/api/v1/admin/users/{id}/revoke-sessions", post(revoke))
        .route("/api/v1/admin/teams", post(create_team))
        .route(
            "/api/v1/admin/teams/{id}",
            patch(update_team).delete(delete_team),
        )
        .route("/api/v1/admin/teams/{id}/members", post(add_member))
        .route(
            "/api/v1/admin/teams/{id}/members/{user}",
            delete(remove_member),
        )
        .route_layer(middleware::from_fn_with_state(state, require_admin));
    Router::new()
        .merge(admin)
        .route("/api/v1/teams", get(list))
        .route("/api/v1/teams/{id}", get(detail))
        .route("/api/v1/docs/{id}/teams", get(grants).post(add_grant))
        .route(
            "/api/v1/docs/{id}/teams/{team}",
            patch(update_grant).delete(remove_grant),
        )
}

async fn require_admin(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    request: Request,
    next: Next,
) -> Response {
    match require_authenticated_user(&ctx, &state.config, &state.store).await {
        Ok(user)
            if user.is_instance_admin && ctx.api_token.as_ref().is_none_or(|t| t.allow_admin) =>
        {
            next.run(request).await
        }
        Ok(_) => error_response(
            StatusCode::FORBIDDEN,
            "ADMIN_REQUIRED",
            "instance administrator access is required",
        ),
        Err(error) => super::server_error_to_response(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Mine,
    All,
}

#[derive(Deserialize)]
struct TeamQuery {
    q: Option<String>,
    scope: Option<Scope>,
}

enum TeamScope {
    All,
    One(Uuid),
    NoTeam,
}

async fn token_team_scope(
    ctx: &RequestContext,
    state: &AppState,
) -> Result<TeamScope, ServerError> {
    if let Some(token) = &ctx.api_token {
        if let Some(team) = token.team_id {
            return Ok(TeamScope::One(team));
        }
        if let Some(doc) = token.doc_id {
            return Ok(state
                .store
                .get_doc_by_id(doc)
                .await?
                .and_then(|d| d.team_id)
                .map_or(TeamScope::NoTeam, TeamScope::One));
        }
    }
    Ok(TeamScope::All)
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Query(input): Query<TeamQuery>,
) -> Reply {
    Ok(Json(
        list_teams(
            &state,
            &ctx,
            input.q.as_deref().unwrap_or_default(),
            matches!(input.scope, Some(Scope::Mine)),
        )
        .await?,
    ))
}

pub(super) async fn list_teams(
    state: &AppState,
    ctx: &RequestContext,
    q: &str,
    mine: bool,
) -> Result<ApiEnvelope<JsonValue>, ServerError> {
    let user = require_authenticated_user(ctx, &state.config, &state.store).await?;
    let team = match token_team_scope(ctx, state).await? {
        TeamScope::All => None,
        TeamScope::One(team) => Some(team),
        TeamScope::NoTeam => {
            return Ok(ApiEnvelope {
                data: json!({"items":[]}),
            })
        }
    };
    let items = state.store.teams(user.id, q, mine, team).await?;
    Ok(ApiEnvelope {
        data: json!({"items":items}),
    })
}

async fn team_detail(state: &AppState, actor: Uuid, team: Uuid) -> Reply {
    let summary = state
        .store
        .teams(actor, "", false, Some(team))
        .await?
        .pop()
        .ok_or_else(missing)?;
    let mut item = json!(summary);
    item["members"] = json!(state.store.team_members(team, None).await?);
    Ok(data(item))
}

async fn detail(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(team): Path<Uuid>,
) -> Reply {
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    match token_team_scope(&ctx, &state).await? {
        TeamScope::All => {}
        TeamScope::One(id) if id == team => {}
        _ => return Err(crate::auth::tokens::scope_denied("team").into()),
    }
    team_detail(&state, user.id, team).await
}

async fn overview(State(state): State<AppState>) -> Reply {
    let (users, sessions, docs, teams) = state.store.overview_counts().await?;
    let cfg = state.config.oidc.clone().unwrap_or_default();
    Ok(data(json!({
        "userCount": users,"mcpEndpointUrl":super::tokens::endpoint(&state),
        "activeSessionCount": sessions,
        "docCount": docs,
        "teamCount": teams,
        "oidcEnabled": state.oidc.is_some(),
        "oidcDisplayName": cfg.display_name,
        "oidcGroupsClaim": cfg.groups_claim,
        "oidcAdminGroups": cfg.admin_groups,
        "oidcSyncGroupsToTeams": cfg.sync_groups_to_teams,
        "localAuthEnabled": state.config.auth.local_admin_enabled(),
        "devOpenAccess": state.config.auth.dev_open_access,
        "dbBackend": state.store.backend_name()
    })))
}

#[derive(Deserialize)]
struct UserQuery {
    q: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

async fn users(State(state): State<AppState>, Query(q): Query<UserQuery>) -> Reply {
    let (items, total) = state
        .store
        .admin_users(
            q.q.as_deref().unwrap_or_default(),
            q.limit.unwrap_or(50).clamp(1, 100),
            q.offset.unwrap_or_default(),
            None,
        )
        .await?;
    Ok(data(json!({"items":items,"total":total})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminInput {
    is_instance_admin: bool,
}

async fn set_admin(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(user): Path<Uuid>,
    Json(input): Json<AdminInput>,
) -> Reply {
    state
        .store
        .set_admin(user, input.is_instance_admin, &state.config)
        .await?;
    audit(
        &state,
        &ctx,
        None,
        "admin.user.update",
        json!({"userId":user,"isInstanceAdmin":input.is_instance_admin}),
    )
    .await;
    let item = state
        .store
        .admin_users("", 1, 0, Some(user))
        .await?
        .0
        .pop()
        .ok_or_else(missing)?;
    Ok(data(json!(item)))
}

async fn revoke(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(user): Path<Uuid>,
) -> Reply {
    state
        .store
        .get_user_by_id(user)
        .await?
        .ok_or_else(missing)?;
    let n = state.store.revoke_sessions(user).await?;
    state.room_hub.revoke_user_everywhere(user).await;
    audit(
        &state,
        &ctx,
        None,
        "admin.sessions.revoke",
        json!({"userId":user,"revokedSessions":n}),
    )
    .await;
    Ok(data(json!({"revokedSessions":n})))
}

async fn audit(
    state: &AppState,
    ctx: &RequestContext,
    doc: Option<Uuid>,
    action: &str,
    metadata: JsonValue,
) {
    record_audit(
        &state.store,
        ctx,
        ctx.session_user.as_ref().map(|user| user.id),
        None,
        None,
        doc,
        action,
        metadata,
    )
    .await
}

async fn create_team(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Json(input): Json<TeamInput>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let id = state.store.save_team(user.id, None, input).await?;
    audit(&state, &ctx, None, "team.create", json!({"teamId":id})).await;
    Ok((StatusCode::CREATED, team_detail(&state, user.id, id).await?))
}

async fn update_team(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    Json(input): Json<TeamInput>,
) -> Reply {
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    state.store.save_team(user.id, Some(id), input).await?;
    audit(&state, &ctx, None, "team.update", json!({"teamId":id})).await;
    team_detail(&state, user.id, id).await
}

async fn change(state: &AppState, team: Uuid, change: TeamChange<'_>) -> Result<(), ServerError> {
    for doc in state.store.change_membership(team, change).await? {
        state.room_hub.notify_acl_change(doc).await;
    }
    Ok(())
}

async fn delete_team(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(team): Path<Uuid>,
) -> Reply {
    change(&state, team, TeamChange::Delete).await?;
    audit(&state, &ctx, None, "team.delete", json!({"teamId":team})).await;
    Ok(data(json!({"deleted":true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberInput {
    user_id: Uuid,
    role: Option<String>,
}

async fn add_member(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(team): Path<Uuid>,
    Json(input): Json<MemberInput>,
) -> Reply {
    let role = input.role.as_deref().unwrap_or("member");
    if !matches!(role, "member" | "lead") {
        return Err(invalid("INVALID_ROLE", "expected member or lead").into());
    }
    change(&state, team, TeamChange::Add(input.user_id, role)).await?;
    audit(
        &state,
        &ctx,
        None,
        "team.member.add",
        json!({"teamId":team,"userId":input.user_id,"role":role}),
    )
    .await;
    let item = state
        .store
        .team_members(team, Some(input.user_id))
        .await?
        .pop()
        .ok_or_else(missing)?;
    Ok(data(json!(item)))
}

async fn remove_member(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path((team, user)): Path<(Uuid, Uuid)>,
) -> Reply {
    change(&state, team, TeamChange::Remove(user)).await?;
    audit(
        &state,
        &ctx,
        None,
        "team.member.remove",
        json!({"teamId":team,"userId":user}),
    )
    .await;
    Ok(data(json!({"removed":true})))
}

async fn grants(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    Path(doc): Path<Uuid>,
) -> Reply {
    require_authenticated_user(&ctx, &state.config, &state.store).await?;
    load_doc_and_authorize(&state, &headers, &ctx, doc, Role::View).await?;
    Ok(data(
        json!({"items":state.store.team_grants(doc,None).await?}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddGrant {
    team_id: Uuid,
    role: String,
    #[serde(default)]
    if_missing: bool,
}

#[derive(Deserialize)]
struct UpdateGrant {
    role: String,
}

async fn add_grant(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    Path(doc): Path<Uuid>,
    Json(input): Json<AddGrant>,
) -> Reply {
    grant(
        &state,
        &ctx,
        &headers,
        doc,
        input.team_id,
        GrantChange::Set(&input.role, input.if_missing),
    )
    .await
}

async fn update_grant(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    Path((doc, team)): Path<(Uuid, Uuid)>,
    Json(input): Json<UpdateGrant>,
) -> Reply {
    grant(
        &state,
        &ctx,
        &headers,
        doc,
        team,
        GrantChange::Update(&input.role),
    )
    .await
}

async fn remove_grant(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    Path((doc, team)): Path<(Uuid, Uuid)>,
) -> Reply {
    grant(&state, &ctx, &headers, doc, team, GrantChange::Remove).await
}

async fn grant(
    state: &AppState,
    ctx: &RequestContext,
    headers: &HeaderMap,
    doc: Uuid,
    team: Uuid,
    op: GrantChange<'_>,
) -> Reply {
    let user = require_authenticated_user(ctx, &state.config, &state.store).await?;
    load_doc_and_authorize(state, headers, ctx, doc, Role::Owner).await?;
    let (action, role) = match op {
        GrantChange::Set(role, _) => ("doc.team.add", Some(role)),
        GrantChange::Update(role) => ("doc.team.update", Some(role)),
        GrantChange::Remove => ("doc.team.remove", None),
    };
    if role.is_some_and(|r| !matches!(r, "view" | "comment" | "suggest" | "edit")) {
        return Err(invalid("INVALID_ROLE", "expected view, comment, suggest or edit").into());
    }
    state.store.change_grant(doc, team, user.id, op).await?;
    state.room_hub.notify_acl_change(doc).await;
    audit(
        state,
        ctx,
        Some(doc),
        action,
        json!({"teamId":team,"role":role}),
    )
    .await;
    if role.is_none() {
        return Ok(data(json!({"removed":true})));
    }
    let item = state
        .store
        .team_grants(doc, Some(team))
        .await?
        .pop()
        .ok_or_else(missing)?;
    Ok(data(json!(item)))
}
