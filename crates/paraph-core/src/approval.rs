use std::{collections::HashMap, rc::Rc};

use loro::LoroDoc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use similar::DiffTag;

use crate::markdown_diff::{
    compatible_kind, content, kind, match_sequence, normalize_node, words, Match,
};
use crate::{export_prosemirror_json, CoreError, ViewProjection};

/// Hashes the exact frontier encoding and baseline JSON stored for an approval.
pub fn compute_frontiers_attestation_hash(
    frontiers_bytes: &[u8],
    baseline_pm_json: &[u8],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"paraph-approval-v1\0");
    for bytes in [frontiers_bytes, baseline_pm_json] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    hash.finalize().into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ApprovalFreshness {
    Fresh,
    Outdated { edit_count: u32 },
}

/// Compares a Full projection captured at approval with the current Full projection.
/// Pass the approved snapshot with its open suggestions intact.
pub fn check_approval_staleness(
    approved_pm_json: &[u8],
    current_doc: &LoroDoc,
) -> Result<ApprovalFreshness, CoreError> {
    let approved = normalized_document(approved_pm_json)?;
    let current =
        normalized_document(&export_prosemirror_json(current_doc, ViewProjection::Full)?)?;
    let edit_count = match_sequence(content(&approved), content(&current), compatible_kind)
        .into_iter()
        .filter(|step| !matches!(step, Match::Equal(..)))
        .count();
    if edit_count == 0 {
        Ok(ApprovalFreshness::Fresh)
    } else {
        Ok(ApprovalFreshness::Outdated {
            edit_count: u32::try_from(edit_count).unwrap_or(u32::MAX),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffSide {
    Old,
    New,
}

/// Attribution from version history for a zero-based block index on one side of a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorAttribution {
    pub block_index: usize,
    pub side: DiffSide,
    pub author_id: String,
    pub author_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffOp {
    Equal,
    Insert,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffSegment {
    pub op: DiffOp,
    pub text: String,
    pub author: Option<AuthorAttribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffBlock {
    pub old_index: Option<usize>,
    pub new_index: Option<usize>,
    pub old_block: Option<Value>,
    pub new_block: Option<Value>,
    pub segments: Vec<DiffSegment>,
    pub type_changed: bool,
    pub attrs_changed: bool,
}

fn normalized_document(bytes: &[u8]) -> Result<Value, CoreError> {
    let value: Value = serde_json::from_slice(bytes)?;
    let mut doc = normalize_node(&value, 0)?;
    if kind(&doc) != "doc" {
        return Err(CoreError::InvalidInput(
            "expected a ProseMirror doc".to_owned(),
        ));
    }
    if content(&doc).is_empty() {
        doc["content"] = json!([{"type": "paragraph"}]);
    }
    Ok(doc)
}

/// Compares normalized ProseMirror snapshots using block and Unicode word diffs.
pub fn diff_prosemirror_versions(
    older_pm_json: &[u8],
    newer_pm_json: &[u8],
    authors: &[AuthorAttribution],
) -> Result<Vec<DiffBlock>, CoreError> {
    let older = normalized_document(older_pm_json)?;
    let newer = normalized_document(newer_pm_json)?;
    let before = content(&older);
    let after = content(&newer);
    let authors: HashMap<_, _> = authors
        .iter()
        .map(|author| ((author.side, author.block_index), author))
        .collect();

    Ok(match_sequence(before, after, compatible_kind)
        .into_iter()
        .map(|step| {
            let (old_index, new_index) = match step {
                Match::Equal(i, j) | Match::Modify(i, j) => (Some(i), Some(j)),
                Match::Delete(i) => (Some(i), None),
                Match::Insert(j) => (None, Some(j)),
            };
            let old = old_index.map(|index| &before[index]);
            let new = new_index.map(|index| &after[index]);
            let old_author =
                old_index.and_then(|index| authors.get(&(DiffSide::Old, index)).copied());
            let new_author =
                new_index.and_then(|index| authors.get(&(DiffSide::New, index)).copied());
            let mut old_units = Vec::new();
            let mut new_units = Vec::new();
            if let Some(old) = old {
                collect_units(old, &mut old_units);
            }
            if let Some(new) = new {
                collect_units(new, &mut new_units);
            }
            let mut segments = Vec::new();
            for (tag, from, to) in words::diff(
                &old_units,
                &new_units,
                |unit| unit.0,
                |equal, _| {
                    !old_units[equal]
                        .iter()
                        .any(|(ch, style)| *ch == '\n' && style.is_empty())
                },
            ) {
                if tag == DiffTag::Equal {
                    push_segment(&mut segments, DiffOp::Equal, &old_units[from], None);
                } else {
                    if !from.is_empty() {
                        push_segment(&mut segments, DiffOp::Delete, &old_units[from], old_author);
                    }
                    if !to.is_empty() {
                        push_segment(&mut segments, DiffOp::Insert, &new_units[to], new_author);
                    }
                }
            }
            let empty_op = match step {
                Match::Insert(_) => Some(DiffOp::Insert),
                Match::Delete(_) => Some(DiffOp::Delete),
                _ => None,
            };
            if let Some(op) = empty_op.filter(|_| segments.is_empty()) {
                push_segment(&mut segments, op, &[], old_author.or(new_author));
            }
            DiffBlock {
                old_index,
                new_index,
                old_block: old.cloned(),
                new_block: new.cloned(),
                segments,
                type_changed: old
                    .zip(new)
                    .is_some_and(|(old, new)| kind(old) != kind(new)),
                attrs_changed: old
                    .zip(new)
                    .is_some_and(|(old, new)| old["attrs"] != new["attrs"]),
            }
        })
        .collect())
}

type InlineUnit = (char, Rc<str>);

fn collect_units(node: &Value, out: &mut Vec<InlineUnit>) {
    let attrs = &node["attrs"];
    let label = |key: &str| attrs[key].as_str().unwrap_or_default();
    let mut marker = match kind(node) {
        "footnoteReference" => format!("[^{}]", label("label")),
        "footnoteDefinition" => format!("[^{}]: ", label("label")),
        "image" => format!("![{}]({})", label("alt"), label("src")),
        "taskList" => attrs["start"]
            .as_u64()
            .map_or_else(String::new, |n| format!("{n}. ")),
        "taskItem" if attrs["checked"] == true => "[x] ".into(),
        "taskItem" => "[ ] ".into(),
        _ => String::new(),
    };
    if kind(node) == "image" && attrs["href"].is_string() {
        marker = format!("[{marker}]({})", label("href"));
    }
    if !marker.is_empty() {
        let style: Rc<str> = attrs.to_string().into();
        out.extend(marker.chars().map(|ch| (ch, Rc::clone(&style))));
    }
    let text = match kind(node) {
        "text" => node["text"].as_str(),
        "hardBreak" => Some("\n"),
        _ => None,
    };
    if let Some(text) = text {
        let style: Rc<str> = node["marks"].to_string().into();
        out.extend(text.chars().map(|ch| (ch, Rc::clone(&style))));
        for mark in node["marks"].as_array().into_iter().flatten() {
            if mark["type"] == "link" {
                if let Some(href) = mark["attrs"]["href"].as_str() {
                    out.extend(
                        format!(" ({href})")
                            .chars()
                            .map(|ch| (ch, Rc::clone(&style))),
                    );
                }
            }
        }
        return;
    }
    for (index, child) in content(node).iter().enumerate() {
        if index > 0
            && !matches!(
                kind(child),
                "text" | "image" | "hardBreak" | "footnoteReference"
            )
        {
            // An empty style distinguishes a block separator from an inline newline.
            out.push(('\n', Rc::from("")));
        }
        collect_units(child, out);
    }
}

fn push_segment(
    out: &mut Vec<DiffSegment>,
    op: DiffOp,
    units: &[InlineUnit],
    author: Option<&AuthorAttribution>,
) {
    out.push(DiffSegment {
        op,
        text: units.iter().map(|unit| unit.0).collect(),
        author: author.cloned(),
    });
}
