use super::decisions::Resolution;
use super::*;
use paraph_core::frontiers_hash as hash;
use paraph_core::{
    apply_raw_markdown_edit_with_anchors, extract_open_suggestions, project_markdown, WriteMode,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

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
pub(crate) enum MarkdownChange {
    Replace(String),
    Section { heading: String, text: String },
    Substring { old: String, text: String },
}
pub(crate) struct AgentRequest {
    pub action: AgentAction,
    pub actor: VerifiedActor,
    pub user_id: Option<Uuid>,
    pub restore_epoch: u64,
    pub link_id: Option<Uuid>,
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
fn apply_agent_markdown_edit(
    staged: &LoroDoc,
    markdown: &str,
    mode: WriteMode,
    actor: &VerifiedActor,
    anchors: &BTreeSet<String>,
) -> Result<(Option<String>, Vec<String>), ServerError> {
    let candidate = match &mode {
        WriteMode::AsSuggestion { sug_id, .. } => Some(sug_id.clone()),
        WriteMode::DirectEdit => None,
    };
    let stats = apply_raw_markdown_edit_with_anchors(staged, markdown, mode, actor, anchors)?;
    let Some(id) = candidate else {
        return Ok((None, stats.warnings));
    };
    Ok((
        extract_open_suggestions(staged)?
            .iter()
            .any(|mark| mark.id == id)
            .then_some(id),
        stats.warnings,
    ))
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
    pub(super) fn check_frontiers(&self, expected: &str) -> Result<(), ServerError> {
        if expected != hash(&self.doc) {
            return Err(ServerError::Conflict {
                code: "FRONTIERS_CONFLICT",
                message: "Document changed. Review the latest changes.".into(),
            });
        }
        Ok(())
    }

    pub(super) async fn agent_action(
        &mut self,
        request: AgentRequest,
    ) -> Result<Value, ServerError> {
        if request.restore_epoch != self.restore_epoch {
            return Err(ServerError::Conflict {
                code: "FRONTIERS_CONFLICT",
                message: "The document was restored. Review it again.".into(),
            });
        }
        let mut suggestion_id = None;
        let mut outcome = None;
        let mut checkpoint = None;
        let mut warnings = Vec::new();
        let staged = match request.action {
            AgentAction::Read(mode) => {
                let (projection, summary) = project_markdown_and_summary(&self.doc, mode)?;
                return Ok(
                    json!({"markdown":projection.markdown,"restoreEpoch":self.restore_epoch,"frontiersHash":hash(&self.doc),"openSuggestionsCount":summary.open_suggestion_count}),
                );
            }
            AgentAction::Suggestions => {
                let items = extract_open_suggestions(&self.doc)?;
                return Ok(
                    json!({"frontiersHash":hash(&self.doc),"summary":{"openSuggestionsCount":items.len()},"items":items}),
                );
            }
            AgentAction::Edit {
                edit,
                mode,
                expected,
            } => {
                if let Some(expected) = expected {
                    self.check_frontiers(&expected)?;
                }
                let markdown = edit.apply(&self.doc)?;
                let staged = self.doc.fork();
                configure_loro_styles(&staged);
                let anchors = self
                    .store
                    .markdown_comment_anchors(self.doc_id, &mode)
                    .await?;
                (suggestion_id, warnings) =
                    apply_agent_markdown_edit(&staged, &markdown, mode, &request.actor, &anchors)?;
                staged
            }
            AgentAction::Resolve(action) => {
                let staged = self.doc.fork();
                configure_loro_styles(&staged);
                let replaced = match &action {
                    Resolution::Undo { decision_id } => Some(*decision_id),
                    _ => None,
                };
                outcome = self
                    .decisions
                    .apply(&staged, &request.actor.actor_key, action)?;
                if outcome
                    .as_ref()
                    .is_some_and(|result| result.resolutions.is_empty())
                {
                    return Ok(
                        json!({"docId": self.doc_id, "frontiersHash": hash(&self.doc),
                        "openSuggestionsCount":extract_open_suggestions(&self.doc)?.len(), "outcome":outcome}),
                    );
                }
                checkpoint = Some((self.doc.oplog_frontiers(), replaced));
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
            actor_name: crate::auth::actor_token_id(&request.actor.actor_key)
                .map(|_| request.actor.display_name.clone()),
            actor_user_id: request.user_id,
            actor_link_id: request.link_id,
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
        let decision_id = checkpoint.map(|(before, replaced)| {
            self.decisions.record(
                batch.actor_key.clone(),
                before,
                self.doc.oplog_frontiers(),
                replaced,
            )
        });
        self.validation_shadow = None;
        self.approx_snapshot_bytes = size;
        self.dirty_since_compaction = true;
        self.ops_since_compaction += 1;
        self.sweep_expired_peers().await;
        self.broadcast_all(&encode_sync_update(self.snapshot_epoch, &batch.update_blob));
        self.reconcile_approval(Some(count)).await;
        let mut response = json!({"docId":self.doc_id,"frontiersHash":hash(&self.doc),"openSuggestionsCount":count});
        if let Some(id) = decision_id {
            response["decisionId"] = json!(id);
        }
        response["outcome"] = json!(outcome);
        response["warnings"] = json!(warnings);
        if let Some(id) = suggestion_id {
            response["suggestionId"] = json!(id);
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paraph_core::apply_raw_markdown_edit;

    #[test]
    fn token_markdown_edit_preserves_pending_owner_insert_and_reports_its_own_id() {
        let doc = LoroDoc::new();
        paraph_core::init_empty_doc(&doc).unwrap();
        let owner = VerifiedActor {
            actor_key: "user:maya".into(),
            display_name: "Maya".into(),
            role: Role::Edit,
        };
        apply_raw_markdown_edit(&doc, "Next dispatch", WriteMode::DirectEdit, &owner).unwrap();
        apply_raw_markdown_edit(
            &doc,
            "Next depot dispatch",
            WriteMode::AsSuggestion {
                sug_id: "original".into(),
                now_ms: 1,
            },
            &owner,
        )
        .unwrap();

        let staged = doc.fork();
        let token = VerifiedActor {
            actor_key: "user:maya/token:claude".into(),
            display_name: "Claude · via Maya".into(),
            role: Role::Suggest,
        };
        let propose = |markdown: &str, id: &str| {
            apply_agent_markdown_edit(
                &staged,
                markdown,
                WriteMode::AsSuggestion {
                    sug_id: id.into(),
                    now_ms: 2,
                },
                &token,
                &BTreeSet::new(),
            )
            .unwrap()
            .0
        };

        // Leaving "depot" out of the source leaves the owner's pending insertion alone.
        assert_eq!(propose("Next dispatch\n\n", "no-change"), None);
        assert_eq!(staged.oplog_vv(), doc.oplog_vv());
        assert_eq!(
            propose("Next express dispatch", "express").as_deref(),
            Some("express")
        );
        assert_ne!(staged.oplog_vv(), doc.oplog_vv());

        let open = extract_open_suggestions(&staged).unwrap();
        assert_eq!(open.len(), 2);
        for (id, author) in [("original", &owner), ("express", &token)] {
            assert!(open
                .iter()
                .any(|s| s.id == id && s.author_id == author.actor_key));
        }
    }
}
