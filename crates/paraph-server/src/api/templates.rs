mod builtin;

use super::versions::{payload, HistoryApiError};
use super::*;
use crate::store::templates::{missing, Changes, TemplateItem};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/templates", get(list).post(create))
        .route("/api/v1/templates/{id}", patch(update).delete(remove))
        .route("/api/v1/docs/{id}/save-template", post(save))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Metadata {
    name: String,
    description: Option<String>,
    category: Option<String>,
    team_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    #[serde(flatten)]
    metadata: Metadata,
    body_md: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    team_id: Option<Uuid>,
}

fn forbidden(message: &str) -> ServerError {
    ServerError::Forbidden {
        code: "FORBIDDEN",
        message: message.into(),
    }
}
fn invalid(message: &str) -> ServerError {
    ServerError::InvalidInput {
        code: "INVALID_INPUT",
        message: message.into(),
    }
}

fn validate(mut c: Changes) -> Result<Changes, ServerError> {
    c.name = c.name.map(|s| s.trim().to_owned());
    c.category = c.category.map(|s| s.trim().to_lowercase());
    c.description = c.description.map(|s| s.trim().to_owned());
    if c.name
        .as_ref()
        .is_some_and(|s| !(1..=120).contains(&s.chars().count()))
    {
        return Err(invalid("name must contain 1 to 120 characters"));
    }
    if c.category
        .as_ref()
        .is_some_and(|s| !(1..=40).contains(&s.chars().count()))
    {
        return Err(invalid("category must contain 1 to 40 characters"));
    }
    if c.description
        .as_ref()
        .is_some_and(|s| s.chars().count() > 400)
    {
        return Err(invalid("description exceeds 400 characters"));
    }
    if c.body_md.as_ref().is_some_and(|s| s.len() > 262144) {
        return Err(invalid("bodyMd exceeds 262144 bytes"));
    }
    Ok(c)
}

fn admin(ctx: &RequestContext, user: &UserRecord) -> bool {
    user.is_instance_admin && ctx.api_token.as_ref().is_none_or(|t| t.allow_admin)
}
fn scope(ctx: &RequestContext, write: bool) -> Result<Option<Uuid>, ServerError> {
    if ctx.capability_only {
        return Err(crate::auth::tokens::scope_denied("templates"));
    }
    if let Some(t) = &ctx.api_token {
        if t.doc_id.is_some() || (write && !t.role_ceiling.can_edit()) {
            return Err(crate::auth::tokens::scope_denied("templates"));
        }
        return Ok(t.team_id);
    }
    Ok(None)
}

fn team_admin(ctx: &RequestContext, user: &UserRecord, team: Option<Uuid>) -> bool {
    admin(ctx, user)
        || (user.is_instance_admin
            && team.is_some()
            && ctx.api_token.as_ref().is_some_and(|t| t.team_id == team))
}

async fn team_filter(
    state: &AppState,
    ctx: &RequestContext,
    user: &UserRecord,
    requested: Option<Uuid>,
    write: bool,
) -> Result<Option<Uuid>, ServerError> {
    let ceiling = scope(ctx, write)?;
    if ceiling.zip(requested).is_some_and(|(a, b)| a != b) {
        return Err(crate::auth::tokens::scope_denied("team"));
    }
    let team = requested.or(ceiling);
    if let Some(id) = team {
        let teams = state.store.teams(user.id, "", false, Some(id)).await?;
        let t = teams.first().ok_or_else(crate::store::teams::missing)?;
        if !t.is_member && !team_admin(ctx, user, team) {
            return Err(forbidden("team membership required"));
        }
    }
    Ok(team)
}

pub(super) async fn lookup(
    state: &AppState,
    ctx: &RequestContext,
    user: &UserRecord,
    key: &str,
) -> Result<TemplateItem, ServerError> {
    let team = scope(ctx, false)?;
    if key.starts_with("builtin:") {
        return builtin::items().find(|t| t.id == key).ok_or_else(missing);
    }
    let id = Uuid::parse_str(key).map_err(|_| missing())?;
    state
        .store
        .visible_templates(user.id, team_admin(ctx, user, team), team, Some(id))
        .await?
        .pop()
        .ok_or_else(missing)
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    filter: Result<Query<Filter>, QueryRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let ceiling = scope(&ctx, false)?;
    let Query(filter) = filter.map_err(|_| invalid("teamId must be a UUID"))?;
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let team = if filter.team_id.is_some() {
        team_filter(&state, &ctx, &user, filter.team_id, false).await?
    } else {
        ceiling
    };
    let mut items: Vec<_> = builtin::items().collect();
    items.extend(
        state
            .store
            .visible_templates(user.id, team_admin(&ctx, &user, team), team, None)
            .await?,
    );
    Ok(Json(ApiEnvelope {
        data: json!({"items":items}),
    }))
}

async fn audit(
    state: &AppState,
    ctx: &RequestContext,
    user: Uuid,
    id: &str,
    action: &'static str,
    doc: Option<Uuid>,
) {
    record_audit(
        &state.store,
        Some(user),
        None,
        None,
        ctx.ip_addr.clone(),
        ctx.user_agent.clone(),
        doc,
        action,
        json!({"templateId":id}),
    )
    .await;
}

async fn insert(
    state: &AppState,
    ctx: &RequestContext,
    user: &UserRecord,
    meta: Metadata,
    body_md: String,
    doc: Option<Uuid>,
) -> Result<Response, HistoryApiError> {
    let team = team_filter(state, ctx, user, meta.team_id, true).await?;
    let fields = validate(Changes {
        name: Some(meta.name),
        description: meta.description,
        category: meta.category,
        body_md: Some(body_md),
    })?;
    let template = state.store.insert_template(user.id, team, fields).await?;
    audit(state, ctx, user.id, &template.id, "template.created", doc).await;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope {
            data: json!({"template":template}),
        }),
    )
        .into_response())
}

async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<Response, HistoryApiError> {
    scope(&ctx, true)?;
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let body = payload(body)?;
    insert(&state, &ctx, &user, body.metadata, body.body_md, None).await
}

async fn save(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<Metadata>, JsonRejection>,
) -> Result<Response, HistoryApiError> {
    scope(&ctx, true)?;
    let user = require_authenticated_user(&ctx, &state.config, &state.store).await?;
    let meta = payload(body)?;
    // Session and bearer identity live in ctx. Capability cookies cannot authorize a template export.
    let (doc, access) =
        load_doc_and_authorize(&state, &HeaderMap::new(), &ctx, id, Role::View).await?;
    if doc.trashed_at.is_some() {
        return Err(ServerError::DocTrashed(id.to_string()).into());
    }
    let document = if state.room_hub.has_active_room(id) {
        export::export_document(&state, &ctx, id, &access).await?
    } else {
        crate::export::persisted_doc(&state.store, id).await?
    };
    let body_md =
        paraph_core::project_markdown(&document, paraph_core::MarkdownExportMode::AcceptedBaseline)
            .map_err(ServerError::from)?
            .markdown;
    insert(&state, &ctx, &user, meta, body_md, Some(id)).await
}

async fn editable(
    state: &AppState,
    ctx: &RequestContext,
    key: &str,
) -> Result<(Uuid, Uuid), ServerError> {
    scope(ctx, true)?;
    let user = require_authenticated_user(ctx, &state.config, &state.store).await?;
    if key.starts_with("builtin:") {
        return Err(ServerError::Forbidden {
            code: "TEMPLATE_BUILTIN",
            message: "built-in templates are read-only".into(),
        });
    }
    let item = lookup(state, ctx, &user, key).await?;
    if !admin(ctx, &user) && item.created_by != Some(user.id.to_string()) {
        return Err(forbidden(
            "only the creator or an instance administrator can modify this template",
        ));
    }
    Ok((user.id, Uuid::parse_str(key).map_err(|_| missing())?))
}

async fn update(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<String>,
    body: Result<Json<Changes>, JsonRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (user, id) = editable(&state, &ctx, &key).await?;
    let template = state
        .store
        .update_template(id, validate(payload(body)?)?)
        .await?;
    audit(&state, &ctx, user, &key, "template.updated", None).await;
    Ok(Json(ApiEnvelope {
        data: json!({"template":template}),
    }))
}
async fn remove(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(key): Path<String>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (user, id) = editable(&state, &ctx, &key).await?;
    state.store.delete_template(id).await?;
    audit(&state, &ctx, user, &key, "template.deleted", None).await;
    Ok(Json(ApiEnvelope {
        data: json!({"deleted":true}),
    }))
}
