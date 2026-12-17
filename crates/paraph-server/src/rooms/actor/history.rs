use loro::Frontiers;
use paraph_core::{export_prosemirror_json, summarize_doc, DiffBlock, ViewProjection};
use serde_json::json;

use super::*;
use crate::store::approvals::{
    ApprovalReport, ApprovalState, ApprovalWrite, ReviewDecision, ReviewDocument,
};
use crate::store::versions::{
    CompactionVersion, NewVersion, VersionAuthor, VersionContent, VersionKind, VersionSummary,
};

pub(super) enum HistoryCommand {
    Agent(
        super::agent::AgentRequest,
        oneshot::Sender<Result<serde_json::Value, ServerError>>,
    ),
    Current(oneshot::Sender<Result<VersionContent, ServerError>>),
    Create {
        label: String,
        created_by: Option<Uuid>,
        created_by_token_id: Option<Uuid>,
        only_changed: bool,
        reply: oneshot::Sender<Result<VersionSummary, ServerError>>,
    },
    Restore {
        version_id: Uuid,
        author: VersionAuthor,
        audit: NewAuditLog,
        reply: oneshot::Sender<Result<VersionSummary, ServerError>>,
    },
    Approvals(oneshot::Sender<Result<ApprovalReport, ServerError>>),
    ApprovalDiff(
        Option<String>,
        oneshot::Sender<Result<Vec<DiffBlock>, ServerError>>,
    ),
    RequestReview {
        actor_id: Uuid,
        reviewer_ids: Vec<Uuid>,
        audit: NewAuditLog,
        reply: oneshot::Sender<Result<ApprovalReport, ServerError>>,
    },
    SubmitReview {
        actor_id: Uuid,
        decision: ReviewDecision,
        expected: Option<String>,
        note: Option<String>,
        audit: NewAuditLog,
        reply: oneshot::Sender<Result<ApprovalReport, ServerError>>,
    },
}

impl HistoryCommand {
    pub(super) fn needs_durable_content(&self) -> bool {
        matches!(
            self,
            Self::Agent(..)
                | Self::Restore { .. }
                | Self::Create { .. }
                | Self::SubmitReview {
                    decision: ReviewDecision::Approved,
                    ..
                }
        )
    }

    pub(super) fn fail(self, error: ServerError) {
        match self {
            Self::Agent(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Current(reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Create { reply, .. } | Self::Restore { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            Self::Approvals(reply)
            | Self::RequestReview { reply, .. }
            | Self::SubmitReview { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            Self::ApprovalDiff(_, reply) => {
                let _ = reply.send(Err(error));
            }
        }
    }
}

impl RoomHub {
    pub(super) async fn history<T>(
        &self,
        doc_id: Uuid,
        command: impl FnOnce(oneshot::Sender<Result<T, ServerError>>) -> HistoryCommand,
    ) -> Result<T, ServerError> {
        let (reply, result) = oneshot::channel();
        let mut cmd = RoomCommand::History(Box::new(command(reply)));
        for _ in 0..3 {
            let room = self.get_or_create_room(doc_id)?;
            match room.tx.send(cmd).await {
                Ok(()) => return result.await.map_err(|_| room_unavailable(doc_id))?,
                Err(err) => cmd = err.0,
            }
        }
        Err(room_unavailable(doc_id))
    }

    pub(crate) async fn current_version(
        &self,
        doc_id: Uuid,
    ) -> Result<VersionContent, ServerError> {
        self.history(doc_id, HistoryCommand::Current).await
    }

    pub(crate) async fn create_version(
        &self,
        doc_id: Uuid,
        label: String,
        created_by: Option<Uuid>,
        created_by_token_id: Option<Uuid>,
        only_changed: bool,
    ) -> Result<VersionSummary, ServerError> {
        self.history(doc_id, |reply| HistoryCommand::Create {
            label,
            created_by,
            created_by_token_id,
            only_changed,
            reply,
        })
        .await
    }

    pub(crate) async fn restore_version(
        &self,
        doc_id: Uuid,
        version_id: Uuid,
        author: VersionAuthor,
        audit: NewAuditLog,
    ) -> Result<VersionSummary, ServerError> {
        self.history(doc_id, |reply| HistoryCommand::Restore {
            version_id,
            author,
            audit,
            reply,
        })
        .await
    }

    pub(crate) async fn approvals(&self, doc_id: Uuid) -> Result<ApprovalReport, ServerError> {
        self.history(doc_id, HistoryCommand::Approvals).await
    }

    pub(crate) async fn approval_diff(
        &self,
        doc_id: Uuid,
        expected: Option<String>,
    ) -> Result<Vec<DiffBlock>, ServerError> {
        self.history(doc_id, |reply| {
            HistoryCommand::ApprovalDiff(expected, reply)
        })
        .await
    }

    pub(crate) async fn request_review(
        &self,
        doc_id: Uuid,
        actor_id: Uuid,
        reviewer_ids: Vec<Uuid>,
        audit: NewAuditLog,
    ) -> Result<ApprovalReport, ServerError> {
        self.history(doc_id, |reply| HistoryCommand::RequestReview {
            actor_id,
            reviewer_ids,
            audit,
            reply,
        })
        .await
    }

    pub(crate) async fn submit_review(
        &self,
        doc_id: Uuid,
        actor_id: Uuid,
        decision: ReviewDecision,
        expected: Option<String>,
        note: Option<String>,
        audit: NewAuditLog,
    ) -> Result<ApprovalReport, ServerError> {
        self.history(doc_id, |reply| HistoryCommand::SubmitReview {
            actor_id,
            decision,
            expected,
            note,
            audit,
            reply,
        })
        .await
    }
}

fn room_unavailable(doc_id: Uuid) -> ServerError {
    ServerError::Protocol(format!("room actor for '{doc_id}' is unavailable"))
}

impl DocRoomActor {
    pub(super) async fn handle_history(&mut self, command: HistoryCommand) {
        if self.trashed {
            command.fail(ServerError::DocTrashed(self.doc_id.to_string()));
            return;
        }
        match command {
            HistoryCommand::Agent(request, reply) => {
                let _ = reply.send(self.agent_action(request).await);
            }
            HistoryCommand::Current(reply) => {
                let _ = reply.send(VersionContent::capture(&self.doc, &self.authors));
            }
            HistoryCommand::Create {
                label,
                created_by,
                created_by_token_id,
                only_changed,
                reply,
            } => {
                let _ = reply.send(
                    self.create_version(label, created_by, created_by_token_id, only_changed)
                        .await,
                );
            }
            HistoryCommand::Restore {
                version_id,
                author,
                audit,
                reply,
            } => {
                let _ = reply.send(self.restore_version(version_id, &author, audit).await);
            }
            HistoryCommand::Approvals(reply) => {
                let _ = reply.send(self.approval_report().await);
            }
            HistoryCommand::ApprovalDiff(expected, reply) => {
                let _ = reply.send(self.approval_diff(expected).await);
            }
            HistoryCommand::RequestReview {
                actor_id,
                reviewer_ids,
                audit,
                reply,
            } => {
                let _ = reply.send(
                    self.write_review(actor_id, ApprovalWrite::Request { reviewer_ids }, audit)
                        .await,
                );
            }
            HistoryCommand::SubmitReview {
                actor_id,
                decision,
                expected,
                note,
                audit,
                reply,
            } => {
                let _ = reply.send(
                    self.submit_review(actor_id, decision, expected, note, audit)
                        .await,
                );
            }
        }
    }

    async fn create_version(
        &mut self,
        label: String,
        created_by: Option<Uuid>,
        created_by_token_id: Option<Uuid>,
        only_changed: bool,
    ) -> Result<VersionSummary, ServerError> {
        let content = VersionContent::capture(&self.doc, &self.authors)?;
        let version = NewVersion::capture(
            &self.doc,
            self.snapshot_epoch,
            VersionKind::Manual,
            Some(label),
            created_by,
            created_by_token_id,
            &content,
        )?;
        let version = self
            .store
            .create_version(self.doc_id, version, only_changed)
            .await?;
        self.sweep_expired_peers().await;
        self.emit_version(&version);
        Ok(version)
    }

    async fn restore_version(
        &mut self,
        version_id: Uuid,
        author: &VersionAuthor,
        mut audit: NewAuditLog,
    ) -> Result<VersionSummary, ServerError> {
        let target = self.store.get_version(self.doc_id, version_id).await?;
        let target_json = target.pm_json(self.max_doc_bytes)?;
        let from = self.doc.oplog_vv();
        let mut staged = self.doc.fork();
        configure_loro_styles(&staged);
        let restored_in_place = Frontiers::decode(&target.frontiers)
            .ok()
            .filter(|target| staged.frontiers_to_vv(target).is_some())
            .is_some_and(|target| {
                staged.revert_to(&target).is_ok()
                    && export_prosemirror_json(&staged, ViewProjection::Full)
                        .is_ok_and(|pm| pm == target_json)
            });
        if !restored_in_place {
            staged = self.doc.fork();
            super::restore::apply_saved_blocks(&staged, &target_json)?;
        }
        let snapshot = staged.export(ExportMode::Snapshot).map_err(crdt_storage)?;
        if snapshot.len() > self.max_doc_bytes {
            return Err(ServerError::InvalidInput {
                code: "DOCUMENT_TOO_LARGE",
                message: "restoring this version exceeds the document size limit".into(),
            });
        }
        let update = staged
            .export(ExportMode::updates(&from))
            .map_err(crdt_storage)?;
        let mut authors = self.authors.clone();
        let inspected = self.doc.fork();
        let status = inspected.import(&update).map_err(crdt_storage)?;
        authors.record(&inspected, &status, author);
        authors.retain_current(&staged);

        let content = VersionContent::capture(&staged, &authors)?;
        let version = NewVersion::capture(
            &staged,
            self.snapshot_epoch,
            VersionKind::Restore,
            None,
            audit.actor_user_id,
            audit.actor_token_id,
            &content,
        )?;
        audit.metadata = json!({ "sourceVersionId": version_id, "versionId": version.id });
        let snapshot_bytes = snapshot.len();
        let input = CompactionInput {
            doc_id: self.doc_id,
            snapshot_epoch: self.snapshot_epoch,
            last_seq: self.last_seq,
            version_vector: version.version_vector.clone(),
            frontiers: version.frontiers.clone(),
            shallow_since_frontiers: staged
                .is_shallow()
                .then(|| staged.shallow_since_frontiers().encode()),
            snapshot_blob: snapshot,
            content_md: Some(content.markdown),
            open_suggestions_count: Some(content.open_suggestions),
        };
        let version = self
            .store
            .compact_with_version(
                input,
                Some(CompactionVersion::Restore { version, audit }),
                Some(&staged),
            )
            .await?
            .ok_or_else(|| ServerError::Storage("restore created no version".into()))?;

        // Keep the active replica on the same causal history and apply the verified forward update.
        if let Err(err) = self.doc.import(&update) {
            error!(doc_id = %self.doc_id, error = %err, "could not import verified restore; using persisted replica");
            self.doc = staged;
        }
        self.authors = authors;
        self.validation_shadow = None;
        self.restore_epoch += 1;
        self.decisions = Default::default();
        self.reset_persistence(snapshot_bytes);
        self.shallow_on_idle = snapshot_bytes >= self.crdt.shallow_threshold_bytes;
        self.sweep_expired_peers().await;
        self.broadcast_all(&crate::rooms::protocol::encode_epoch_update(
            self.snapshot_epoch,
            self.restore_epoch,
            &update,
        ));
        let peers: Vec<_> = self.peers.keys().copied().collect();
        for id in peers {
            self.send_auth_status(id, None, None);
        }
        self.emit_version(&version);
        self.reconcile_approval(Some(content.open_suggestions))
            .await;
        Ok(version)
    }

    async fn submit_review(
        &mut self,
        actor_id: Uuid,
        decision: ReviewDecision,
        expected: Option<String>,
        note: Option<String>,
        mut audit: NewAuditLog,
    ) -> Result<ApprovalReport, ServerError> {
        if matches!(decision, ReviewDecision::Approved) {
            self.check_frontiers(expected.as_deref().unwrap_or_default())?;
        }
        let content = VersionContent::capture(&self.doc, &self.authors)?;
        let version = match decision {
            ReviewDecision::Approved => Some(NewVersion::capture(
                &self.doc,
                self.snapshot_epoch,
                VersionKind::Approval,
                None,
                Some(actor_id),
                audit.actor_token_id,
                &content,
            )?),
            ReviewDecision::ChangesRequested => None,
        };
        audit.metadata =
            json!({ "status": decision, "versionId": version.as_ref().map(|version| version.id) });
        self.write_review(
            actor_id,
            ApprovalWrite::Submit {
                decision,
                note,
                version: version.map(Box::new),
            },
            audit,
        )
        .await
    }

    async fn write_review(
        &mut self,
        actor_id: Uuid,
        write: ApprovalWrite,
        audit: NewAuditLog,
    ) -> Result<ApprovalReport, ServerError> {
        let document = self.review_document(None)?;
        let state = self
            .store
            .write_approval(self.doc_id, actor_id, write, audit, &document)
            .await?;
        self.review_status = state.status;
        self.sweep_expired_peers().await;
        self.emit_approval(state.status.as_str());
        Ok(state.report)
    }

    fn review_document(
        &self,
        open_suggestions: Option<i32>,
    ) -> Result<ReviewDocument<'_>, ServerError> {
        Ok(ReviewDocument {
            doc: &self.doc,
            max_doc_bytes: self.max_doc_bytes,
            open_suggestions: match open_suggestions {
                Some(count) => count,
                None => summarize_doc(&self.doc)?.open_suggestion_count as i32,
            },
            previous_status: self.review_status,
        })
    }

    async fn approval_report(&mut self) -> Result<ApprovalReport, ServerError> {
        Ok(self.refresh_approval(None).await?.report)
    }

    async fn approval_diff(
        &mut self,
        expected: Option<String>,
    ) -> Result<Vec<DiffBlock>, ServerError> {
        if let Some(hash) = expected {
            self.check_frontiers(&hash)?;
        }
        let version_id = self
            .refresh_approval(None)
            .await?
            .compare_version
            .ok_or_else(|| ServerError::NotFound {
                code: "APPROVAL_NOT_FOUND",
                message: "this document has no approval snapshot in the current review round"
                    .into(),
            })?;
        let approval = self.store.get_version(self.doc_id, version_id).await?;
        let current = VersionContent::capture(&self.doc, &self.authors)?;
        VersionContent::diff(
            &approval.pm_json(self.max_doc_bytes)?,
            &current.pm_json,
            &current.authors,
            None,
        )
    }

    pub(super) async fn reconcile_approval(&mut self, open_suggestions: Option<i32>) {
        if matches!(
            self.review_status,
            ReviewStatus::Approved | ReviewStatus::ApprovedOutdated | ReviewStatus::InReview
        ) {
            if let Err(err) = self.refresh_approval(open_suggestions).await {
                error!(doc_id = %self.doc_id, error = %err, "could not refresh approval status");
            }
        }
    }

    async fn refresh_approval(
        &mut self,
        open_suggestions: Option<i32>,
    ) -> Result<ApprovalState, ServerError> {
        let document = self.review_document(open_suggestions)?;
        let state = self.store.review_state(self.doc_id, &document).await?;
        if self.review_status != state.status {
            self.store
                .set_review_status(self.doc_id, state.status)
                .await?;
            self.review_status = state.status;
            self.sweep_expired_peers().await;
            self.emit_approval(state.status.as_str());
        }
        Ok(state)
    }

    pub(super) fn emit_version(&mut self, version: &VersionSummary) {
        self.emit_history_event(DocEvent::VersionCreated {
            id: self.doc_id,
            version_id: &version.id,
        });
    }

    fn emit_approval(&mut self, review_status: &str) {
        self.emit_history_event(DocEvent::ApprovalUpdated {
            id: self.doc_id,
            review_status,
        });
    }

    fn emit_history_event(&mut self, event: DocEvent<'_>) {
        match encode_doc_event(&event) {
            Ok(frame) => self.broadcast_all(&frame),
            Err(err) => {
                error!(doc_id = %self.doc_id, error = %err, "could not encode history event")
            }
        }
    }

    pub(super) fn reset_persistence(&mut self, snapshot_bytes: usize) {
        self.pending_wal.clear();
        self.pending_wal_bytes = 0;
        self.wal_retry_attempt = 0;
        self.compact_retry_attempt = 0;
        self.ops_since_compaction = 0;
        self.dirty_since_compaction = false;
        self.approx_snapshot_bytes = snapshot_bytes;
    }
}

pub(super) fn crdt_storage(error: impl std::fmt::Display) -> ServerError {
    ServerError::Storage(format!("version CRDT operation failed: {error}"))
}
