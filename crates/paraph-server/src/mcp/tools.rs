use super::*;
use crate::api::{load_doc_and_authorize, record_audit, require_authenticated_user};
use crate::rooms::actor::agent::{AgentAction, AgentRequest, MarkdownChange, Resolution};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    handler::Handler,
    routing::any_service,
};
use paraph_core::{MarkdownExportMode, Role, VerifiedActor, WriteMode};
use uuid::Uuid;

pub(super) struct Session<'a> {
    pub state: &'a AppState,
    pub context: &'a RequestContext,
    pub rest: Router,
    pub headers: HeaderMap,
}
type ResultValue = Result<Value, String>;
fn id(args: &Value, key: &str) -> Result<Uuid, String> {
    args[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("expected UUID for {key}"))
}
fn failure(e: crate::ServerError) -> String {
    use crate::ServerError::*;
    match e {
        Forbidden { code, message }
        | Conflict { code, message }
        | InvalidInput { code, message }
        | Unauthorized { code, message } => format!("{code}: {message}"),
        Core(e) => e.to_string(),
        other => {
            tracing::warn!(error=%other,"MCP operation failed");
            "document operation failed".into()
        }
    }
}
impl Session<'_> {
    async fn rest(&self, method: &str, path: String, args: &Value) -> ResultValue {
        let mut url = openidconnect::reqwest::Url::parse("http://internal.invalid")
            .expect("valid static URL");
        url.set_path(&path);
        if method == "GET" {
            for (key, value) in args.as_object().into_iter().flatten() {
                if key != "docId" || path.ends_with("/audit-logs") {
                    if let Some(v) = value.as_str() {
                        url.query_pairs_mut().append_pair(key, v);
                    } else if value.is_number() {
                        url.query_pairs_mut().append_pair(key, &value.to_string());
                    }
                }
            }
        }
        let mut req = Request::builder()
            .method(method)
            .uri(format!(
                "{}{}",
                url.path(),
                url.query().map(|q| format!("?{q}")).unwrap_or_default()
            ))
            .header("Content-Type", "application/json")
            .body(Body::from(args.to_string()))
            .map_err(|e| e.to_string())?;
        req.extensions_mut().insert(self.context.clone());
        let response = any_service(self.rest.clone()).call(req, ()).await;
        let ok = response.status().is_success();
        let data: Value = serde_json::from_slice(
            &to_bytes(response.into_body(), 32 * 1024 * 1024)
                .await
                .map_err(|e| e.to_string())?,
        )
        .map_err(|_| "invalid REST response")?;
        if ok {
            Ok(data["data"].clone())
        } else {
            Err(data["error"].to_string())
        }
    }
    pub async fn call(&self, name: &str, args: &Value) -> ResultValue {
        let doc = args.get("docId").map(|_| id(args, "docId")).transpose()?;
        let base = doc
            .map(|id| format!("/api/v1/docs/{id}"))
            .unwrap_or_default();
        let get = |suffix: &str| self.rest("GET", format!("{base}{suffix}"), args);
        let post = |suffix: &str| self.rest("POST", format!("{base}{suffix}"), args);
        let value = match name {
            "doc_read" | "doc_outline" | "suggestions_list" | "doc_edit_markdown"
            | "doc_patch_section" | "suggestion_resolve" => {
                self.room(name, doc.ok_or("missing docId")?, args).await?
            }
            "docs_list" => self.rest("GET", "/api/v1/docs".into(), args).await?,
            "templates_list" => self.rest("GET", "/api/v1/templates".into(), args).await?,
            "list_folders" => self.rest("GET", "/api/v1/folders".into(), args).await?,
            "get_backlinks" => get("/backlinks").await?,
            "teams_list" => self.rest("GET", "/api/v1/teams".into(), args).await?,
            "users_search" => {
                let user =
                    require_authenticated_user(self.context, &self.state.config, &self.state.store)
                        .await
                        .map_err(failure)?;
                if !user.is_instance_admin
                    || self
                        .context
                        .api_token
                        .as_ref()
                        .is_some_and(|t| !t.allow_admin)
                {
                    return Err("ADMIN_REQUIRED".into());
                }
                self.rest("GET", "/api/v1/users".into(), args).await?
            }
            "audit_logs_list" => {
                self.rest("GET", "/api/v1/admin/audit-logs".into(), args)
                    .await?
            }
            "doc_create" => self.rest("POST", "/api/v1/docs".into(), args).await?,
            "doc_update_meta" => self.rest("PATCH", base.clone(), args).await?,
            "comments_list" => get("/comments").await?,
            "comment_create" => post("/comments").await?,
            "comment_reply" => {
                post(&format!("/comments/{}/messages", id(args, "commentId")?)).await?
            }
            "comment_resolve" => {
                post(&format!(
                    "/comments/{}/{}",
                    id(args, "commentId")?,
                    if args["resolved"] == true {
                        "resolve"
                    } else {
                        "reopen"
                    }
                ))
                .await?
            }
            "versions_list" => {
                let mut result = get("/versions").await?;
                if let (Some(n), Some(list)) = (args["limit"].as_u64(), result.as_array_mut()) {
                    list.truncate(n as usize);
                }
                result
            }
            "version_create" => {
                self.rest(
                    "POST",
                    format!("{base}/versions"),
                    &json!({"label":args["label"].as_str().unwrap_or("Saved version")}),
                )
                .await?
            }
            "version_diff" => {
                self.rest(
                    "GET",
                    format!("{base}/versions/{}/diff", id(args, "fromVersionId")?),
                    &json!({"compareTo":args["toVersionId"].as_str().unwrap_or("current")}),
                )
                .await?
            }
            "approvals_list" => get("/approvals").await?,
            "approval_submit" => post("/approvals").await?,
            "review_request" => post("/review-request").await?,
            "doc_members_list" => get("/members").await?,
            "doc_member_upsert" => post("/members").await?,
            "doc_teams_list" => get("/teams").await?,
            "doc_team_upsert" => post("/teams").await?,
            "share_links_list" => get("/share-links").await?,
            "share_link_create" => post("/share-links").await?,
            _ => return Err("unknown tool".into()),
        };
        if matches!(
            name,
            "doc_create"
                | "doc_update_meta"
                | "doc_edit_markdown"
                | "doc_patch_section"
                | "suggestion_resolve"
                | "comment_create"
                | "comment_reply"
                | "comment_resolve"
                | "version_create"
                | "approval_submit"
                | "review_request"
                | "doc_member_upsert"
                | "doc_team_upsert"
                | "share_link_create"
        ) {
            let user =
                require_authenticated_user(self.context, &self.state.config, &self.state.store)
                    .await
                    .map_err(failure)?;
            let mut metadata = json!({"via":"mcp"});
            if let Some(t) = &self.context.api_token {
                metadata["tokenId"] = json!(t.id);
            }
            record_audit(
                &self.state.store,
                Some(user.id),
                None,
                None,
                self.context.ip_addr.clone(),
                self.context.user_agent.clone(),
                doc.or_else(|| value["id"].as_str()?.parse().ok()),
                name,
                metadata,
            )
            .await;
        }
        Ok(value)
    }
    async fn room(&self, name: &str, doc_id: Uuid, args: &Value) -> ResultValue {
        let string = |k: &str| {
            args[k]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("expected {k}"))
        };
        let (required, action) = match name {
            "suggestions_list" => (Role::View, AgentAction::Suggestions),
            "doc_read" | "doc_outline" => {
                let mode = match args["mode"].as_str() {
                    None | Some("accepted") => MarkdownExportMode::AcceptedBaseline,
                    Some("critic") => MarkdownExportMode::CriticMarkup,
                    _ => return Err("invalid read mode".into()),
                };
                (Role::View, AgentAction::Read(mode))
            }
            "suggestion_resolve" => {
                let resolution = match string("action")?.as_str() {
                    "accept" => Resolution::Accept(string("suggestionId")?),
                    "reject" => Resolution::Reject(string("suggestionId")?),
                    "accept_all" => Resolution::AcceptAll,
                    "reject_all" => Resolution::RejectAll,
                    _ => return Err("invalid resolution action".into()),
                };
                (Role::Edit, AgentAction::Resolve(resolution))
            }
            _ => {
                let (required, mode) = match string("mode")?.as_str() {
                    "edit" => (Role::Edit, WriteMode::DirectEdit),
                    "suggest" => (
                        Role::Suggest,
                        WriteMode::AsSuggestion {
                            sug_id: Uuid::now_v7().to_string(),
                            now_ms: (time::OffsetDateTime::now_utc().unix_timestamp_nanos()
                                / 1_000_000) as i64,
                        },
                    ),
                    _ => return Err("invalid write mode".into()),
                };
                let edit = if name == "doc_edit_markdown" {
                    MarkdownChange::Replace(string("markdown")?)
                } else {
                    let text = string("newText")?;
                    match (args["heading"].as_str(), args["oldText"].as_str()) {
                        (Some(s), None) => MarkdownChange::Section {
                            heading: s.into(),
                            text,
                        },
                        (None, Some(s)) => MarkdownChange::Substring {
                            old: s.into(),
                            text,
                        },
                        _ => return Err("specify exactly one of heading or oldText".into()),
                    }
                };
                (
                    required,
                    AgentAction::Edit {
                        edit,
                        mode,
                        expected: args["expectedFrontiersHash"].as_str().map(str::to_owned),
                    },
                )
            }
        };
        let (doc, access) =
            load_doc_and_authorize(self.state, &self.headers, self.context, doc_id, required)
                .await
                .map_err(failure)?;
        let actor = VerifiedActor {
            actor_key: access.actor_key,
            display_name: access.display_name,
            role: access.role,
        };
        let mut value = self
            .state
            .room_hub
            .agent_action(
                doc_id,
                AgentRequest {
                    actor,
                    user_id: access.user.map(|u| u.id),
                    color: access.color_index,
                    action,
                },
            )
            .await
            .map_err(failure)?;
        let suggestion = value
            .as_object_mut()
            .and_then(|o| o.remove("suggestionId"))
            .filter(|_| name == "doc_edit_markdown" && self.context.api_token.is_some())
            .and_then(|v| v.as_str().map(str::to_owned));
        if let (Some(target), Some(user)) = (suggestion, self.context.session_user.as_ref()) {
            use crate::store::notifications::{Kind, Notice};
            match self.state.store.suggestion_recipients(&doc).await {
                Ok(users) => {
                    self.state
                        .publish(
                            Notice {
                                doc: &doc,
                                actor: Some(user.id),
                                actor_name: &user.display_name,
                                kind: Kind::AgentSuggestion,
                                target,
                                excerpt: "",
                            },
                            users,
                        )
                        .await
                }
                Err(err) => {
                    tracing::warn!(%err,%doc_id,"failed to load suggestion notification recipients")
                }
            }
        }
        if name == "doc_read" {
            for (key, v) in [
                ("docId", json!(doc.id)),
                ("slug", json!(doc.slug)),
                ("title", json!(doc.title)),
                ("role", json!(access.role)),
                ("openCommentsCount", json!(doc.open_comments_count)),
            ] {
                value[key] = v;
            }
        }
        if name == "doc_outline" {
            let blocks = paraph_core::parse_markdown_to_blocks(
                value["markdown"].as_str().unwrap_or_default(),
            )
            .map_err(|e| e.to_string())?;
            let mut headings = Vec::new();
            let mut parents: Vec<(u64, usize)> = Vec::new();
            for block in blocks.iter().filter(|b| b["type"] == "heading") {
                let level = block["attrs"]["level"].as_u64().unwrap_or(1);
                while parents.last().is_some_and(|p| p.0 >= level) {
                    parents.pop();
                }
                let title = block["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<String>();
                let i = headings.len();
                headings
                    .push(json!({"level":level,"title":title,"parent":parents.last().map(|p|p.1)}));
                parents.push((level, i));
            }
            value = json!({"headings":headings});
        }
        Ok(value)
    }
}
