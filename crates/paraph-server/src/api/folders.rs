use super::versions::{payload, HistoryApiError};
use super::*;
use crate::auth::tokens::scope_denied;
use crate::store::folders::{missing, FolderListFilter, FolderRecord};
use crate::store::links::MAX_BACKLINKS;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/folders", get(list).post(create))
        .route("/api/v1/folders/{id}", patch(update).delete(remove))
        .route("/api/v1/docs/{id}/backlinks", get(backlinks))
}

/// Distinguishes an omitted field (`None`) from an explicit `null` (`Some(None)`).
pub(super) fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    team_id: Option<Uuid>,
    scope: Option<DocScope>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    name: String,
    parent_id: Option<Uuid>,
    team_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Update {
    name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    parent_id: Option<Option<Uuid>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BacklinkRecord {
    id: Uuid,
    slug: String,
    title: String,
    team_name: Option<String>,
    team_id: Option<Uuid>,
    folder_id: Option<Uuid>,
    updated_at: String,
}

/// The authenticated user acting on folders, with the API token's team ceiling.
struct Caller {
    user: UserRecord,
    admin: bool,
    token_team: Option<Uuid>,
}

impl Caller {
    async fn new(state: &AppState, ctx: &RequestContext, write: bool) -> Result<Self, ServerError> {
        if ctx.capability_only {
            return Err(scope_denied("folders"));
        }
        if let Some(token) = &ctx.api_token {
            if token.doc_id.is_some() || (write && !token.role_ceiling.can_edit()) {
                return Err(scope_denied("folders"));
            }
        }
        let user = require_authenticated_user(ctx, &state.config, &state.store).await?;
        Ok(Self {
            admin: user.is_instance_admin && ctx.api_token.as_ref().is_none_or(|t| t.allow_admin),
            token_team: ctx.api_token.as_ref().and_then(|t| t.team_id),
            user,
        })
    }

    async fn in_team(&self, state: &AppState, team: Uuid) -> Result<bool, ServerError> {
        if self.token_team.is_some_and(|scoped| scoped != team) {
            return Ok(false);
        }
        let teams = state
            .store
            .teams(self.user.id, "", false, Some(team))
            .await?;
        let Some(found) = teams.first() else {
            return Ok(false);
        };
        Ok(found.is_member
            || self.admin
            || (self.user.is_instance_admin && self.token_team == Some(team)))
    }

    async fn can_access(
        &self,
        state: &AppState,
        folder: &FolderRecord,
    ) -> Result<bool, ServerError> {
        match folder.team_id {
            Some(team) => self.in_team(state, team).await,
            None => Ok(self.token_team.is_none() && folder.owner_id == Some(self.user.id)),
        }
    }

    async fn require_mutable_folder(&self, state: &AppState, id: Uuid) -> Result<(), ServerError> {
        let folder = self.folder(state, id).await?;
        if state.config.demo.enabled && folder.owner_id != Some(self.user.id) {
            return Err(ServerError::Forbidden {
                code: "DEMO_RESTRICTED",
                message: "Demo guests can only change folders they created.".into(),
            });
        }
        Ok(())
    }

    /// Loads a folder, hiding folders outside the caller's reach as missing.
    async fn folder(&self, state: &AppState, id: Uuid) -> Result<FolderRecord, ServerError> {
        match state.store.folder(id).await? {
            Some(folder) if self.can_access(state, &folder).await? => Ok(folder),
            _ => Err(missing()),
        }
    }
}

/// Checks that a document owned by `owner` in `team` may be filed into `folder`.
pub(super) async fn check_doc_folder(
    state: &AppState,
    ctx: &RequestContext,
    folder: Uuid,
    team: Option<Uuid>,
    owner: Uuid,
) -> Result<(), ServerError> {
    let caller = Caller::new(state, ctx, false).await?;
    if !caller.folder(state, folder).await?.same_scope(team, owner) {
        return Err(crate::store::folders::invalid(
            "FOLDER_SCOPE_MISMATCH",
            "the folder belongs to a different team or owner than the document",
        ));
    }
    Ok(())
}

async fn audit(state: &AppState, ctx: &RequestContext, user: Uuid, action: &str, id: Uuid) {
    record_audit(
        &state.store,
        ctx,
        Some(user),
        None,
        None,
        None,
        action,
        json!({"folderId": id}),
    )
    .await;
}

async fn list(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    filter: Result<Query<Filter>, QueryRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let Query(filter) = filter.map_err(|err| ServerError::InvalidInput {
        code: "INVALID_QUERY",
        message: err.body_text(),
    })?;
    Ok(Json(
        list_folders(&state, &ctx, filter.team_id, filter.scope).await?,
    ))
}

pub(super) async fn list_folders(
    state: &AppState,
    ctx: &RequestContext,
    team_id: Option<Uuid>,
    scope: Option<DocScope>,
) -> Result<ApiEnvelope<serde_json::Value>, ServerError> {
    let caller = Caller::new(state, ctx, false).await?;
    let filter = match (team_id.or(caller.token_team), scope) {
        (Some(team), _) => {
            if !caller.in_team(state, team).await? {
                return Err(ServerError::Forbidden {
                    code: "FORBIDDEN",
                    message: "team membership required".into(),
                });
            }
            FolderListFilter::Team(team)
        }
        (None, Some(DocScope::Personal)) => FolderListFilter::Personal(caller.user.id),
        (None, _) => FolderListFilter::Member(caller.user.id),
    };
    let items = state.store.list_folders(filter).await?;
    Ok(ApiEnvelope {
        data: json!({ "items": items }),
    })
}

async fn create(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<Response, HistoryApiError> {
    let caller = Caller::new(&state, &ctx, true).await?;
    let body = payload(body)?;
    if caller
        .token_team
        .zip(body.team_id)
        .is_some_and(|(scoped, team)| scoped != team)
    {
        return Err(scope_denied("team").into());
    }
    let parent = match body.parent_id {
        Some(id) => Some(caller.folder(&state, id).await?),
        None => None,
    };
    // A subfolder defaults to its parent's team.
    let team = body
        .team_id
        .or(caller.token_team)
        .or_else(|| parent.as_ref().and_then(|p| p.team_id));
    if let Some(team) = team {
        if !caller.in_team(&state, team).await? {
            return Err(ServerError::Forbidden {
                code: "TEAM_MEMBERSHIP_REQUIRED",
                message: "team membership is required".into(),
            }
            .into());
        }
    }
    let folder = state
        .store
        .insert_folder(&body.name, body.parent_id, caller.user.id, team)
        .await?;
    audit(&state, &ctx, caller.user.id, "folder.created", folder.id).await;
    Ok((StatusCode::CREATED, Json(ApiEnvelope { data: folder })).into_response())
}

async fn update(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    body: Result<Json<Update>, JsonRejection>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let caller = Caller::new(&state, &ctx, true).await?;
    let body = payload(body)?;
    caller.require_mutable_folder(&state, id).await?;
    if let Some(Some(parent)) = body.parent_id {
        caller.folder(&state, parent).await?;
    }
    let folder = state
        .store
        .update_folder(id, body.name.as_deref(), body.parent_id)
        .await?;
    audit(&state, &ctx, caller.user.id, "folder.updated", id).await;
    Ok(Json(ApiEnvelope { data: folder }))
}

async fn remove(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, HistoryApiError> {
    let caller = Caller::new(&state, &ctx, true).await?;
    caller.require_mutable_folder(&state, id).await?;
    state.store.delete_folder(id).await?;
    audit(&state, &ctx, caller.user.id, "folder.deleted", id).await;
    Ok(Json(ApiEnvelope {
        data: json!({ "deleted": true }),
    }))
}

/// Lists documents linking to `id`, keeping only sources the caller can also view. Candidates
/// are paged so that sources hidden from the caller never crowd out visible ones.
async fn backlinks(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, HistoryApiError> {
    let (target, _) = load_doc_and_authorize(&state, &headers, &ctx, id, Role::View).await?;
    if target.trashed_at.is_some() {
        return Err(ServerError::DocNotFound(id.to_string()).into());
    }
    let mut items = Vec::new();
    let mut after = None;
    'pages: loop {
        let page = state.store.backlink_page(id, after.as_ref()).await?;
        let exhausted = page.len() < crate::store::links::BACKLINK_PAGE;
        for cursor in page {
            if let Some(item) = visible_source(&state, &ctx, &headers, cursor.id).await? {
                items.push(item);
                if items.len() == MAX_BACKLINKS {
                    break 'pages;
                }
            }
            after = Some(cursor);
        }
        if exhausted {
            break;
        }
    }
    Ok(Json(ApiEnvelope {
        data: json!({ "items": items }),
    }))
}

async fn visible_source(
    state: &AppState,
    ctx: &RequestContext,
    headers: &HeaderMap,
    id: Uuid,
) -> Result<Option<BacklinkRecord>, ServerError> {
    let Some(doc) = state.store.get_doc_by_id(id).await? else {
        return Ok(None);
    };
    if doc.trashed_at.is_some() {
        return Ok(None);
    }
    let access = match resolve_doc_access_with_mode(
        headers,
        ctx,
        &doc,
        state.cookie_policy,
        &state.config,
        &state.store,
        DocAccessMode::ActiveLink,
    )
    .await
    {
        Ok(access) => access,
        // An API token scoped elsewhere cannot see the source document.
        Err(ServerError::Forbidden { .. }) => None,
        Err(err) => return Err(err),
    };
    Ok(access
        .filter(|a| a.role >= Role::View)
        .map(|_| BacklinkRecord {
            id: doc.id,
            slug: doc.slug,
            title: doc.title,
            team_name: doc.team_name,
            team_id: doc.team_id,
            folder_id: doc.folder_id,
            updated_at: doc.updated_at,
        }))
}
