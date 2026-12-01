use super::*;
use paraph_core::{apply_raw_markdown_edit, extract_open_suggestions, project_markdown, WriteMode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(crate) enum AgentAction {
    Read(MarkdownExportMode),
    Suggestions,
    Edit {
        edit: MarkdownChange,
        mode: WriteMode,
        expected: Option<String>,
    },
    Resolve(Resolution),
}
pub(crate) enum Resolution {
    Accept(String),
    Reject(String),
    AcceptAll,
    RejectAll,
}
pub(crate) enum MarkdownChange {
    Replace(String),
    Section { heading: String, text: String },
    Substring { old: String, text: String },
}
pub(crate) struct AgentRequest {
    pub action: AgentAction,
    pub actor: VerifiedActor,
    pub user_id: Option<Uuid>,
    pub color: u8,
}
impl RoomHub {
    pub(crate) async fn agent_action(
        &self,
        id: Uuid,
        request: AgentRequest,
    ) -> Result<Value, ServerError> {
        self.history(id, |reply| HistoryCommand::Agent(request, reply))
            .await
    }
}
fn hash(doc: &LoroDoc) -> String {
    crate::auth::tokens::hex_encode(&Sha256::digest(doc.oplog_frontiers().encode()))
}
fn ambiguous() -> ServerError {
    ServerError::Conflict {
        code: "PATCH_TARGET_CONFLICT",
        message: "expected exactly one matching target".into(),
    }
}
impl MarkdownChange {
    fn apply(self, doc: &LoroDoc) -> Result<String, ServerError> {
        if let Self::Replace(text) = self {
            return Ok(text);
        }
        let md = project_markdown(doc, MarkdownExportMode::AcceptedBaseline)?.markdown;
        match self {
            Self::Substring { old, text } => {
                let first = md.find(&old).ok_or_else(ambiguous)?;
                if old.is_empty()
                    || md[first + old.chars().next().unwrap().len_utf8()..].contains(&old)
                {
                    return Err(ambiguous());
                }
                Ok(md.replacen(&old, &text, 1))
            }
            Self::Section { heading, text } => {
                let mut offset = 0;
                let mut headings = Vec::new();
                let mut fence = None;
                for line in md.split_inclusive('\n') {
                    let s = line.trim_end();
                    let start = offset;
                    offset += line.len();
                    if s.starts_with("```") || s.starts_with("~~~") {
                        let ch = s.as_bytes()[0];
                        let width = s.bytes().take_while(|b| *b == ch).count();
                        if fence.is_none() {
                            fence = Some((ch, width));
                        } else if fence.is_some_and(|(c, n)| {
                            c == ch && width >= n && s[width..].trim().is_empty()
                        }) {
                            fence = None;
                        }
                        continue;
                    }
                    let depth = s.bytes().take_while(|b| *b == b'#').count();
                    if fence.is_none() && (1..=6).contains(&depth) && s[depth..].starts_with(' ') {
                        headings.push((s[depth..].trim(), depth, start, offset));
                    }
                }
                let mut matches = headings.iter().filter(|h| h.0 == heading.trim());
                let &(_, depth, _, start) = matches.next().ok_or_else(ambiguous)?;
                if matches.next().is_some() {
                    return Err(ambiguous());
                }
                let end = headings
                    .iter()
                    .find(|h| h.2 >= start && h.1 <= depth)
                    .map_or(md.len(), |h| h.2);
                Ok(format!(
                    "{}\n{}\n\n{}",
                    md[..start].trim_end(),
                    text,
                    &md[end..]
                ))
            }
            Self::Replace(_) => unreachable!(),
        }
    }
}
impl DocRoomActor {
    pub(super) async fn agent_action(
        &mut self,
        request: AgentRequest,
    ) -> Result<Value, ServerError> {
        let mut suggestion_id = None;
        let staged = match request.action {
            AgentAction::Read(mode) => {
                let (projection, summary) = project_markdown_and_summary(&self.doc, mode)?;
                return Ok(
                    json!({"markdown":projection.markdown,"restoreEpoch":self.restore_epoch,"frontiersHash":hash(&self.doc),"openSuggestionsCount":summary.open_suggestion_count}),
                );
            }
            AgentAction::Suggestions => {
                let items = extract_open_suggestions(&self.doc)?;
                return Ok(json!({"summary":{"openSuggestionsCount":items.len()},"items":items}));
            }
            AgentAction::Edit {
                edit,
                mode,
                expected,
            } => {
                if expected.is_some_and(|v| v != hash(&self.doc)) {
                    return Err(ServerError::Conflict {
                        code: "FRONTIERS_CONFLICT",
                        message: "document changed since it was read".into(),
                    });
                }
                let markdown = edit.apply(&self.doc)?;
                let staged = self.doc.fork();
                configure_loro_styles(&staged);
                let candidate = match &mode {
                    WriteMode::AsSuggestion { sug_id, .. } => Some(sug_id.clone()),
                    WriteMode::DirectEdit => None,
                };
                let diff = apply_raw_markdown_edit(&staged, &markdown, mode, &request.actor)?;
                if diff.blocks_inserted + diff.blocks_modified + diff.blocks_deleted > 0 {
                    suggestion_id = candidate;
                }
                staged
            }
            AgentAction::Resolve(action) => {
                let staged = self.doc.fork();
                configure_loro_styles(&staged);
                match action {
                    Resolution::Accept(id) => {
                        paraph_core::accept_suggestion(&staged, &id)?;
                    }
                    Resolution::Reject(id) => {
                        paraph_core::reject_suggestion(&staged, &id)?;
                    }
                    Resolution::AcceptAll => {
                        paraph_core::accept_all_suggestions(&staged)?;
                    }
                    Resolution::RejectAll => {
                        paraph_core::reject_all_suggestions(&staged)?;
                    }
                }
                staged
            }
        };
        let size = staged
            .export(ExportMode::Snapshot)
            .map_err(crdt_storage)?
            .len();
        if size > self.max_doc_bytes {
            return Err(ServerError::InvalidInput {
                code: "DOCUMENT_TOO_LARGE",
                message: "document exceeds configured limit".into(),
            });
        }
        let update = staged
            .export(ExportMode::updates(&self.doc.oplog_vv()))
            .map_err(crdt_storage)?;
        let (projection, summary) =
            project_markdown_and_summary(&staged, MarkdownExportMode::AcceptedBaseline)?;
        let count = summary.open_suggestion_count as i32;
        let batch = PendingWalUpdate {
            actor_user_id: request.user_id,
            actor_link_id: None,
            actor_key: request.actor.actor_key.clone(),
            update_blob: update,
        };
        self.last_seq = self
            .store
            .append_updates(
                self.doc_id,
                self.snapshot_epoch,
                std::slice::from_ref(&batch),
                Some(&projection.markdown),
                Some(count),
            )
            .await?;
        let imported = self.doc.import(&batch.update_blob).map_err(crdt_storage)?;
        self.authors.record(
            &self.doc,
            &imported,
            &VersionAuthor {
                actor_key: request.actor.actor_key,
                name: request.actor.display_name,
                color_index: request.color,
            },
        );
        self.validation_shadow = None;
        self.approx_snapshot_bytes = size;
        self.dirty_since_compaction = true;
        self.ops_since_compaction += 1;
        self.sweep_expired_peers().await;
        self.broadcast_all(&encode_sync_update(self.snapshot_epoch, &batch.update_blob));
        self.reconcile_approval(Some(count)).await;
        let mut response = json!({"docId":self.doc_id,"frontiersHash":hash(&self.doc),"openSuggestionsCount":count});
        if let Some(id) = suggestion_id {
            response["suggestionId"] = json!(id);
        }
        Ok(response)
    }
}
