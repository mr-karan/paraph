use super::*;
use loro::event::{Diff, DiffBatch, ListDiffItem};
use loro::{Frontiers, TextDelta};
use paraph_core::{extract_open_suggestions, BulkResolutionOutcome};
use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;

const HISTORY_LIMIT: usize = 32;

#[derive(serde::Deserialize)]
pub(crate) struct Reviewed {
    id: String,
    revision: String,
}

#[derive(serde::Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Resolution {
    Accept {
        suggestion_id: String,
        revision: String,
    },
    Reject {
        suggestion_id: String,
        revision: String,
    },
    AcceptAll {
        suggestions: Vec<Reviewed>,
    },
    RejectAll {
        suggestions: Vec<Reviewed>,
    },
    Undo {
        decision_id: Uuid,
    },
}

fn conflict() -> ServerError {
    ServerError::Conflict {
        code: "SUGGESTION_CONFLICT",
        message:
            "This suggestion conflicts with recent edits to that block and could not be applied."
                .into(),
    }
}

#[derive(Default)]
pub(super) struct Decisions(VecDeque<Checkpoint>);

struct Checkpoint {
    id: Uuid,
    actor: String,
    before: Frontiers,
    after: Frontiers,
}

impl Decisions {
    pub(super) fn record(
        &mut self,
        actor: String,
        before: Frontiers,
        after: Frontiers,
        replaced: Option<Uuid>,
    ) -> Uuid {
        if let Some(id) = replaced {
            self.0.retain(|item| item.id != id);
        }
        if self.0.len() >= HISTORY_LIMIT {
            self.0.pop_front();
        }
        let id = Uuid::now_v7();
        self.0.push_back(Checkpoint {
            id,
            actor,
            before,
            after,
        });
        id
    }

    pub(super) fn apply(
        &self,
        doc: &LoroDoc,
        actor: &str,
        action: Resolution,
    ) -> Result<Option<BulkResolutionOutcome>, ServerError> {
        let accept = matches!(
            action,
            Resolution::Accept { .. } | Resolution::AcceptAll { .. }
        );
        match action {
            Resolution::Accept {
                suggestion_id,
                revision,
            }
            | Resolution::Reject {
                suggestion_id,
                revision,
            } => {
                if !extract_open_suggestions(doc)?
                    .iter()
                    .any(|item| item.id == suggestion_id && item.revision == revision)
                {
                    return Err(conflict());
                }
                let result = if accept {
                    paraph_core::accept_suggestion(doc, &suggestion_id)
                } else {
                    paraph_core::reject_suggestion(doc, &suggestion_id)
                };
                Ok(Some(BulkResolutionOutcome {
                    resolutions: vec![result.map_err(|_| conflict())?],
                    skipped: Vec::new(),
                }))
            }
            Resolution::AcceptAll { suggestions } | Resolution::RejectAll { suggestions } => {
                let reviewed: BTreeMap<_, _> = suggestions
                    .into_iter()
                    .map(|item| (item.id, item.revision))
                    .collect();
                let result = paraph_core::resolve_reviewed_suggestions(doc, &reviewed, accept)?;
                // Every reviewed item was already decided by another reviewer.
                if result.resolutions.is_empty()
                    && !reviewed.is_empty()
                    && result
                        .skipped
                        .iter()
                        .all(|s| !reviewed.contains_key(&s.sug_id))
                {
                    return Err(conflict());
                }
                Ok(Some(result))
            }
            Resolution::Undo { decision_id } => {
                let item = self
                    .0
                    .iter()
                    .find(|item| item.id == decision_id && item.actor == actor)
                    .ok_or_else(conflict)?;
                item.invert(doc)?;
                Ok(None)
            }
        }
    }
}

// Both diffs start immediately after the decision. Mark changes and deletions
// consume existing characters. An insertion occupies a gap in that same space.
fn spans(diff: &Diff<'_>) -> Vec<Range<usize>> {
    let mut pos = 0;
    let mut spans = Vec::new();
    let mut step = |len, changed| {
        if changed {
            spans.push(pos..pos + len);
        }
        pos += len;
    };
    match diff {
        Diff::Text(delta) => {
            for item in delta {
                match item {
                    TextDelta::Retain { retain, attributes } => step(*retain, attributes.is_some()),
                    TextDelta::Delete { delete } => step(*delete, true),
                    TextDelta::Insert { .. } => step(0, true),
                }
            }
        }
        Diff::List(delta) => {
            for item in delta {
                match item {
                    ListDiffItem::Retain { retain } => step(*retain, false),
                    ListDiffItem::Delete { delete } => step(*delete, true),
                    ListDiffItem::Insert { .. } => step(0, true),
                }
            }
        }
        _ => {}
    }
    spans
}

fn overlaps(inverse: &DiffBatch, later: &DiffBatch) -> bool {
    let edits: HashMap<_, _> = later.iter().collect();
    inverse.iter().any(|(id, change)| {
        let Some(edit) = edits.get(id) else {
            return false;
        };
        if let (Diff::Map(a), Diff::Map(b)) = (change, *edit) {
            return a.updated.keys().any(|key| b.updated.contains_key(key));
        }
        let other = spans(edit);
        spans(change)
            .iter()
            .any(|a| other.iter().any(|b| a.start < b.end && b.start < a.end))
    })
}

impl Checkpoint {
    fn invert(&self, doc: &LoroDoc) -> Result<(), ServerError> {
        let current = doc.oplog_frontiers();
        let mut inverse = doc
            .inner()
            .diff(&self.after, &self.before)
            .map_err(|_| conflict())?;
        if current != self.after {
            let later = doc
                .inner()
                .diff(&self.after, &current)
                .map_err(|_| conflict())?;
            let original = doc.fork_at(&self.after).map_err(|_| conflict())?;
            if overlaps(&inverse.clone().into(), &later.clone().into())
                || inverse.iter().any(|(id, _)| {
                    original.get_path_to_container(id).is_some()
                        && doc.get_path_to_container(id).is_none()
                })
            {
                return Err(conflict());
            }
            // Use Loro's undo transformation, preserving subsequent insertions and list offsets.
            inverse.transform(&later, true);
            let visible: Vec<_> = later
                .iter()
                .filter(|(id, _)| doc.get_path_to_container(id).is_some())
                .map(|(id, _)| id.clone())
                .collect();
            doc.inner().apply_diff(inverse).map_err(|_| conflict())?;
            // A structural inverse must not hide a block someone has since edited.
            if visible
                .iter()
                .any(|id| doc.get_path_to_container(id).is_none())
            {
                return Err(conflict());
            }
        } else {
            doc.inner().apply_diff(inverse).map_err(|_| conflict())?;
        }
        doc.commit();
        if doc.oplog_frontiers() == current {
            return Err(conflict());
        }
        validate_doc_schema(doc).map_err(|_| conflict())
    }
}
