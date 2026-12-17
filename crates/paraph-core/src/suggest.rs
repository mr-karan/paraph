mod blocks;
pub use blocks::{
    build_suggest_block_attr, build_suggest_delete_multiblock, build_suggest_insert_blocks,
    build_suggest_join_blocks, build_suggest_replace_blocks, build_suggest_split_paragraph,
    build_suggest_split_paragraph_utf16,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use loro::event::{Diff, ListDiffItem};
use loro::{
    CommitOptions, Container, ContainerID, ContainerTrait, ExportMode, LoroDoc, LoroMap, LoroText,
    LoroValue, TextDelta, ValueOrContainer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::error::{CoreError, SuggestViolation};
use crate::schema::{
    block_groups, block_op, block_source_digest, block_suggestion, configure_loro_styles,
    is_safe_link_href, json_to_loro_value, owner_actor_key, previous_block_state, read_node_name,
    validate_doc_schema, BlockOp, BlockReplacement, VerifiedActor, ALLOWED_CONTENT_MARKS,
    ATTRIBUTES_KEY, CHILDREN_KEY, MAX_SCHEMA_DEPTH, NODE_NAME_KEY, ROOT_DOC_KEY,
    SUGGESTION_BLOCK_KEY,
};

pub const DEFAULT_COALESCE_WINDOW_MS: i64 = 5_000;

const SUGGEST_ORIGIN: &str = "sys:suggest";
const EXPAND_AFTER_CONTENT_MARKS: &[&str] = &["bold", "italic", "strike"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestCoalesceContext {
    pub active_sug_id: Option<String>,
    pub active_sug_updated_at_ms: Option<i64>,
    pub now_ms: i64,
    pub coalesce_window_ms: i64,
}

impl SuggestCoalesceContext {
    pub fn fresh(now_ms: i64) -> Self {
        Self {
            active_sug_id: None,
            active_sug_updated_at_ms: None,
            now_ms,
            coalesce_window_ms: DEFAULT_COALESCE_WINDOW_MS,
        }
    }

    pub fn with_active(
        active_sug_id: impl Into<String>,
        active_sug_updated_at_ms: i64,
        now_ms: i64,
    ) -> Self {
        Self {
            active_sug_id: Some(active_sug_id.into()),
            active_sug_updated_at_ms: Some(active_sug_updated_at_ms),
            now_ms,
            coalesce_window_ms: DEFAULT_COALESCE_WINDOW_MS,
        }
    }

    fn within_window(&self) -> bool {
        self.active_sug_updated_at_ms.is_some_and(|updated| {
            self.now_ms >= updated && self.now_ms - updated <= self.coalesce_window_ms
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestOpResult {
    pub sug_id: String,
    pub parent_id: Option<String>,
    pub created_new: bool,
    pub removed_empty_suggestion: bool,
    pub update_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormatOp {
    Add,
    Remove,
}

impl FormatOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedSuggestDelta {
    pub touched_suggestion_ids: Vec<String>,
    pub exact_snapshot_bytes: Option<usize>,
}

/// Converts a UTF-16 code unit offset (used by JS/ProseMirror) into a Unicode scalar offset
/// (used by Rust `LoroText`). Rejects offsets beyond text length or splitting a surrogate pair.
pub fn utf16_offset_to_unicode(text: &str, utf16_offset: usize) -> Result<usize, CoreError> {
    let mut cur_utf16 = 0usize;
    let mut cur_unicode = 0usize;
    if utf16_offset == 0 {
        return Ok(0);
    }
    for ch in text.chars() {
        cur_utf16 += ch.len_utf16();
        cur_unicode += 1;
        if cur_utf16 == utf16_offset {
            return Ok(cur_unicode);
        }
        if cur_utf16 > utf16_offset {
            return Err(CoreError::InvalidInput(format!(
                "UTF-16 offset {utf16_offset} splits a surrogate pair"
            )));
        }
    }
    Err(CoreError::InvalidInput(format!(
        "UTF-16 offset {utf16_offset} out of bounds (text UTF-16 length is {cur_utf16})"
    )))
}

/// Converts a Unicode scalar offset into a UTF-16 code unit offset.
pub fn unicode_offset_to_utf16(text: &str, unicode_offset: usize) -> Result<usize, CoreError> {
    let mut cur_utf16 = 0usize;
    let mut cur_unicode = 0usize;
    if unicode_offset == 0 {
        return Ok(0);
    }
    for ch in text.chars() {
        cur_utf16 += ch.len_utf16();
        cur_unicode += 1;
        if cur_unicode == unicode_offset {
            return Ok(cur_utf16);
        }
    }
    Err(CoreError::InvalidInput(format!(
        "Unicode offset {unicode_offset} out of bounds (text Unicode length is {cur_unicode})"
    )))
}

/// UTF-16 wrapper around [`build_suggest_text_edit`] for JS/ProseMirror callers via WASM.
pub fn build_suggest_text_edit_utf16(
    doc: &LoroDoc,
    container_id: &ContainerID,
    delete_range_utf16: Range<usize>,
    insert_text: &str,
    actor: &VerifiedActor,
    new_sug_id: &str,
    ctx: &SuggestCoalesceContext,
) -> Result<SuggestOpResult, CoreError> {
    let full = match find_reachable_text_or_empty_textblock(doc, container_id)? {
        TextEditTarget::Text { text, .. } => text.to_string(),
        TextEditTarget::EmptyTextblock { .. } => String::new(),
    };
    let start = utf16_offset_to_unicode(&full, delete_range_utf16.start)?;
    let end = utf16_offset_to_unicode(&full, delete_range_utf16.end)?;
    build_suggest_text_edit(
        doc,
        container_id,
        start..end,
        insert_text,
        actor,
        new_sug_id,
        ctx,
    )
}

/// UTF-16 wrapper around [`build_suggest_format_edit`] for JS/ProseMirror callers via WASM.
#[allow(clippy::too_many_arguments)]
pub fn build_suggest_format_edit_utf16(
    doc: &LoroDoc,
    container_id: &ContainerID,
    range_utf16: Range<usize>,
    mark_type: &str,
    mark_attrs: Option<JsonValue>,
    op: FormatOp,
    actor: &VerifiedActor,
    new_sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    let (text, _) = find_reachable_text(doc, container_id)?;
    let full = text.to_string();
    let start = utf16_offset_to_unicode(&full, range_utf16.start)?;
    let end = utf16_offset_to_unicode(&full, range_utf16.end)?;
    build_suggest_format_edit(
        doc,
        container_id,
        start..end,
        mark_type,
        mark_attrs,
        op,
        actor,
        new_sug_id,
        now_ms,
    )
}

pub(crate) fn validate_sug_id(sug_id: &str) -> Result<(), CoreError> {
    if sug_id.is_empty() || sug_id.contains(':') {
        return Err(CoreError::InvalidInput(format!(
            "suggestion id '{sug_id}' must be non-empty and must not contain ':'"
        )));
    }
    Ok(())
}

fn validate_actor_can_suggest(actor: &VerifiedActor) -> Result<(), CoreError> {
    if !actor.role.can_suggest() {
        return Err(CoreError::PermissionDenied(format!(
            "role {:?} is not permitted to create suggestions",
            actor.role
        )));
    }
    if actor.actor_key.is_empty() {
        return Err(CoreError::InvalidInput(
            "actor_key must not be empty".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn is_active_mark_value(val: &LoroValue) -> bool {
    !matches!(val, LoroValue::Null | LoroValue::Bool(false))
}

pub(crate) fn extract_str_field<'a>(val: &'a LoroValue, field: &str) -> Option<&'a str> {
    let LoroValue::Map(map) = val else {
        return None;
    };
    match map.get(field) {
        Some(LoroValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

pub(crate) fn extract_parent_id(val: &LoroValue) -> Result<Option<String>, String> {
    let LoroValue::Map(map) = val else {
        return Err("suggestion metadata must be a map".to_owned());
    };
    match map.get("parentId") {
        None | Some(LoroValue::Null) => Ok(None),
        Some(LoroValue::String(s)) if !s.is_empty() && !s.contains(':') => Ok(Some(s.to_string())),
        Some(other) => Err(format!("invalid parentId value: {other:?}")),
    }
}

fn has_valid_timestamp(val: &LoroValue) -> bool {
    let LoroValue::Map(map) = val else {
        return false;
    };
    match map.get("createdAt") {
        Some(LoroValue::I64(_)) => true,
        Some(LoroValue::Double(f)) => f.is_finite(),
        _ => false,
    }
}

fn make_suggestion_meta(
    sug_id: &str,
    actor: &VerifiedActor,
    created_at_ms: i64,
    parent_id: Option<&str>,
) -> LoroValue {
    let mut map = HashMap::with_capacity(5);
    map.insert("id".to_owned(), LoroValue::String(sug_id.to_owned().into()));
    map.insert(
        "authorId".to_owned(),
        LoroValue::String(actor.actor_key.clone().into()),
    );
    map.insert(
        "authorName".to_owned(),
        LoroValue::String(actor.display_name.clone().into()),
    );
    map.insert("createdAt".to_owned(), LoroValue::I64(created_at_ms));
    map.insert(
        "parentId".to_owned(),
        match parent_id {
            Some(p) => LoroValue::String(p.to_owned().into()),
            None => LoroValue::Null,
        },
    );
    LoroValue::Map(map.into())
}

fn make_suggestion_format_meta(
    sug_id: &str,
    actor: &VerifiedActor,
    created_at_ms: i64,
    parent_id: Option<&str>,
    op: FormatOp,
    mark_type: &str,
    mark_attrs: Option<&JsonValue>,
) -> LoroValue {
    let mut map = HashMap::with_capacity(8);
    map.insert("id".to_owned(), LoroValue::String(sug_id.to_owned().into()));
    map.insert(
        "authorId".to_owned(),
        LoroValue::String(actor.actor_key.clone().into()),
    );
    map.insert(
        "authorName".to_owned(),
        LoroValue::String(actor.display_name.clone().into()),
    );
    map.insert("createdAt".to_owned(), LoroValue::I64(created_at_ms));
    map.insert(
        "parentId".to_owned(),
        match parent_id {
            Some(p) => LoroValue::String(p.to_owned().into()),
            None => LoroValue::Null,
        },
    );
    map.insert(
        "op".to_owned(),
        LoroValue::String(op.as_str().to_owned().into()),
    );
    map.insert(
        "markType".to_owned(),
        LoroValue::String(mark_type.to_owned().into()),
    );
    map.insert(
        "markAttrs".to_owned(),
        mark_attrs.map_or(LoroValue::Null, json_to_loro_value),
    );
    LoroValue::Map(map.into())
}

/// Snapshot of active attributes per Unicode character in a `LoroText`.
fn char_attrs_snapshot(text: &LoroText) -> Vec<BTreeMap<String, LoroValue>> {
    let mut chars = Vec::with_capacity(text.len_unicode());
    let LoroValue::List(runs) = text.get_richtext_value() else {
        return chars;
    };
    for run in runs.iter() {
        let LoroValue::Map(run_map) = run else {
            continue;
        };
        let Some(LoroValue::String(s)) = run_map.get("insert") else {
            continue;
        };
        let count = s.chars().count();
        if count == 0 {
            continue;
        }
        let mut active = BTreeMap::new();
        if let Some(LoroValue::Map(attrs_map)) = run_map.get("attributes") {
            for (k, v) in attrs_map.iter() {
                if is_active_mark_value(v) {
                    active.insert(k.clone(), v.clone());
                }
            }
        }
        for _ in 0..count {
            chars.push(active.clone());
        }
    }
    chars
}

fn owned_mark(meta: &LoroValue, actor_key: &str) -> bool {
    extract_str_field(meta, "authorId").map(owner_actor_key) == Some(owner_actor_key(actor_key))
}

/// Finds the innermost `suggestionInsert:<id>` owned by a different author on a character.
/// When nested insertions exist (`S1` -> `S2`), prefers the childmost suggestion (one not
/// referenced as `parentId` by another `suggestionInsert` on the same character).
fn innermost_other_author_insert(
    attrs: &BTreeMap<String, LoroValue>,
    actor_key: &str,
) -> Option<String> {
    let mut candidates: Vec<(String, Option<String>)> = Vec::new();
    let mut referenced_as_parent: HashSet<String> = HashSet::new();

    for (k, v) in attrs {
        if let Some(id) = k.strip_prefix("suggestionInsert:") {
            let parent = extract_parent_id(v).ok().flatten();
            if let Some(ref p) = parent {
                referenced_as_parent.insert(p.clone());
            }
            if extract_str_field(v, "authorId") != Some(actor_key) {
                candidates.push((id.to_owned(), parent));
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }

    // Prefer an other-author suggestionInsert not superseded as parent by another other-author insert.
    let other_parents: HashSet<&str> = candidates
        .iter()
        .filter_map(|(_, p)| p.as_deref())
        .collect();
    if let Some((leaf_id, _)) = candidates
        .iter()
        .find(|(id, _)| !other_parents.contains(id.as_str()))
    {
        return Some(leaf_id.clone());
    }
    candidates.first().map(|(id, _)| id.clone())
}

/// Finds the innermost other-author `suggestionInsert:<id>` strictly enclosing a boundary
/// defined by surviving left and right neighbor character indices.
fn strictly_enclosing_other_author_insert_neighbors(
    chars: &[BTreeMap<String, LoroValue>],
    left_idx: Option<usize>,
    right_idx: Option<usize>,
    actor_key: &str,
) -> Option<String> {
    let left = chars.get(left_idx?)?;
    let right = chars.get(right_idx?)?;

    let mut shared = BTreeMap::new();
    for (k, v) in left {
        if k.starts_with("suggestionInsert:") && right.contains_key(k) {
            shared.insert(k.clone(), v.clone());
        }
    }
    innermost_other_author_insert(&shared, actor_key)
}

/// Finds the innermost other-author `suggestionInsert:<id>` strictly enclosing a boundary `pos`
/// (i.e. present on BOTH `pos - 1` and `pos`).
fn strictly_enclosing_other_author_insert(
    chars: &[BTreeMap<String, LoroValue>],
    pos: usize,
    actor_key: &str,
) -> Option<String> {
    strictly_enclosing_other_author_insert_neighbors(
        chars,
        pos.checked_sub(1),
        (pos < chars.len()).then_some(pos),
        actor_key,
    )
}

/// Returns `Some((own_sug_id, own_parent_id))` if this character is an unaccepted `suggestionInsert`
/// belonging to `actor_key` and carries NO non-ancestor `suggestion*` mark by another author
/// (meaning `actor_key` is allowed to hard-delete it directly in place).
fn own_deletable_insertion_info(
    attrs: &BTreeMap<String, LoroValue>,
    actor_key: &str,
) -> Option<(String, Option<String>)> {
    let mut own_inserts: Vec<(String, Option<String>)> = Vec::new();
    let mut all_inserts: HashMap<String, Option<String>> = HashMap::new();

    for (k, v) in attrs {
        if let Some(id) = k.strip_prefix("suggestionInsert:") {
            let parent = extract_parent_id(v).ok().flatten();
            all_inserts.insert(id.to_owned(), parent.clone());
            if owned_mark(v, actor_key) {
                own_inserts.push((id.to_owned(), parent));
            }
        }
    }

    if own_inserts.is_empty() {
        return None;
    }

    // Collect transitive ancestor IDs of `actor_key`'s own insertion(s) on this character.
    let mut own_ancestors: HashSet<String> = HashSet::new();
    for (_, parent_opt) in &own_inserts {
        let mut cursor = parent_opt.clone();
        let mut hops = 0usize;
        while let Some(pid) = cursor {
            if hops > MAX_SCHEMA_DEPTH || !own_ancestors.insert(pid.clone()) {
                break;
            }
            cursor = all_inserts.get(&pid).cloned().flatten();
            hops += 1;
        }
    }

    // Reject if any other author has a mark on this char that is NOT an ancestor suggestionInsert.
    for (k, v) in attrs {
        if !k.starts_with("suggestion") {
            continue;
        }
        let is_own = owned_mark(v, actor_key);
        if is_own {
            continue;
        }
        if let Some(id) = k.strip_prefix("suggestionInsert:") {
            if own_ancestors.contains(id) {
                continue;
            }
        }
        return None;
    }

    // Pick the leafmost own insertion.
    let own_parent_refs: HashSet<&str> = own_inserts
        .iter()
        .filter_map(|(_, p)| p.as_deref())
        .collect();
    if let Some(found) = own_inserts
        .iter()
        .find(|(id, _)| !own_parent_refs.contains(id.as_str()))
    {
        return Some(found.clone());
    }
    own_inserts.into_iter().next()
}

fn is_textblock_node_name(node_name: &str) -> bool {
    matches!(node_name, "paragraph" | "heading" | "codeBlock")
}

enum TextEditTarget {
    Text {
        text: LoroText,
        #[allow(dead_code)]
        owner_node_name: String,
    },
    EmptyTextblock {
        block_map: LoroMap,
        #[allow(dead_code)]
        owner_node_name: String,
    },
}

fn find_reachable_text_or_empty_textblock(
    doc: &LoroDoc,
    target_id: &ContainerID,
) -> Result<TextEditTarget, CoreError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.is_empty() {
        return Err(CoreError::InvalidInput(
            "document root 'doc' is uninitialized".to_owned(),
        ));
    }
    find_text_or_empty_textblock_in_node(&root, target_id, 0)?.ok_or_else(|| {
        CoreError::InvalidInput(format!(
            "container '{target_id}' is not a reachable LoroText or empty textblock under root 'doc'"
        ))
    })
}

fn find_text_or_empty_textblock_in_node(
    map: &LoroMap,
    target_id: &ContainerID,
    depth: usize,
) -> Result<Option<TextEditTarget>, CoreError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Ok(None);
    }
    let node_name = read_node_name(map)?;
    if &map.id() == target_id && is_textblock_node_name(&node_name) {
        if let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY)
        {
            if children.is_empty() {
                return Ok(Some(TextEditTarget::EmptyTextblock {
                    block_map: map.clone(),
                    owner_node_name: node_name,
                }));
            }
            if children.len() == 1 {
                if let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(0) {
                    if text.len_unicode() == 0 {
                        return Ok(Some(TextEditTarget::Text {
                            text,
                            owner_node_name: node_name,
                        }));
                    }
                }
            }
        }
        return Ok(None);
    }
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(None);
    };
    for idx in 0..children.len() {
        match children.get(idx) {
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                if &text.id() == target_id {
                    return Ok(Some(TextEditTarget::Text {
                        text,
                        owner_node_name: node_name,
                    }));
                }
            }
            Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                if let Some(found) =
                    find_text_or_empty_textblock_in_node(&child_map, target_id, depth + 1)?
                {
                    return Ok(Some(found));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn find_reachable_text(
    doc: &LoroDoc,
    target_id: &ContainerID,
) -> Result<(LoroText, String), CoreError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.is_empty() {
        return Err(CoreError::InvalidInput(
            "document root 'doc' is uninitialized".to_owned(),
        ));
    }
    find_text_in_node(&root, target_id, 0)?.ok_or_else(|| {
        CoreError::InvalidInput(format!(
            "LoroText container '{target_id}' is not reachable from root 'doc'"
        ))
    })
}

fn find_text_in_node(
    map: &LoroMap,
    target_id: &ContainerID,
    depth: usize,
) -> Result<Option<(LoroText, String)>, CoreError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Ok(None);
    }
    let node_name = read_node_name(map)?;
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(None);
    };
    for idx in 0..children.len() {
        match children.get(idx) {
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                if &text.id() == target_id {
                    return Ok(Some((text, node_name)));
                }
            }
            Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                if let Some(found) = find_text_in_node(&child_map, target_id, depth + 1)? {
                    return Ok(Some(found));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

pub(crate) fn doc_contains_suggestion_id(doc: &LoroDoc, sug_id: &str) -> bool {
    let root = doc.get_map(ROOT_DOC_KEY);
    descendants_contain_suggestion(&root, Some(sug_id), 0)
}

pub(crate) fn has_pending_descendants(node: &LoroMap) -> bool {
    descendants_contain_suggestion(node, None, 0)
}

// Exclude the node's own structural marker when checking a source block.
fn descendants_contain_suggestion(node: &LoroMap, id: Option<&str>, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH {
        return false;
    }
    let Some(children) = crate::schema::node_children(node) else {
        return false;
    };
    for i in 0..children.len() {
        match children.get(i) {
            Some(ValueOrContainer::Container(Container::Map(child))) => {
                if block_suggestion(&child)
                    .is_some_and(|meta| id.is_none() || extract_str_field(&meta, "id") == id)
                    || descendants_contain_suggestion(&child, id, depth + 1)
                {
                    return true;
                }
            }
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                let LoroValue::List(runs) = text.get_richtext_value() else {
                    continue;
                };
                for run in runs.iter() {
                    let LoroValue::Map(run) = run else { continue };
                    let Some(LoroValue::Map(attrs)) = run.get("attributes") else {
                        continue;
                    };
                    if attrs.iter().any(|(key, value)| {
                        is_active_mark_value(value)
                            && key.starts_with("suggestion")
                            && id.is_none_or(|id| key.split(':').nth(1) == Some(id))
                    }) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// A suggestion can contain several spans, even adjacent identical backspaces.
/// Label each with its first Loro ID so coalescing never re-snapshots an old span.
/// Compare text rather than live IDs because undo can re-create the characters.
pub(crate) fn mark_deletion(
    text: &LoroText,
    range: Range<usize>,
    key: &str,
    meta: LoroValue,
) -> Result<(), CoreError> {
    use loro::cursor::Side;
    use sha2::{Digest, Sha256};

    let first = text
        .get_cursor(range.start, Side::Middle)
        .and_then(|c| c.id)
        .ok_or_else(|| CoreError::InvalidInput("missing deletion source".into()))?;
    let digest = Sha256::digest(text.slice(range.start, range.end)?.as_bytes());
    let mut fields = meta.into_map().expect("suggestion metadata is a map");
    fields.make_mut().insert(
        "deletionSource".into(),
        format!("{first}:{digest:x}").into(),
    );
    text.mark(range, key, LoroValue::Map(fields))?;
    Ok(())
}

fn text_has_suggestion_insert(text: &LoroText, sug_id: &str) -> bool {
    let ins_key = format!("suggestionInsert:{sug_id}");
    if let LoroValue::List(runs) = text.get_richtext_value() {
        for run in runs.iter() {
            if let LoroValue::Map(rm) = run {
                if let Some(LoroValue::Map(attrs)) = rm.get("attributes") {
                    if attrs.get(&ins_key).is_some_and(is_active_mark_value) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Deterministically builds a Suggest-mode text edit (insert, delete, replace, own-insertion
/// in-place edit, 5s contiguous coalescing, and nested parent linkage) on `doc`, commits with
/// origin `"sys:suggest"`, and returns the incremental Loro update bytes.
pub fn build_suggest_text_edit(
    doc: &LoroDoc,
    container_id: &ContainerID,
    delete_range: Range<usize>,
    insert_text: &str,
    actor: &VerifiedActor,
    new_sug_id: &str,
    ctx: &SuggestCoalesceContext,
) -> Result<SuggestOpResult, CoreError> {
    validate_actor_can_suggest(actor)?;
    validate_sug_id(new_sug_id)?;

    if delete_range.start > delete_range.end {
        return Err(CoreError::InvalidInput(format!(
            "invalid delete_range {}..{}",
            delete_range.start, delete_range.end
        )));
    }
    if delete_range.is_empty() && insert_text.is_empty() {
        return Err(CoreError::InvalidInput(
            "suggest text edit must delete or insert at least one character".to_owned(),
        ));
    }

    configure_loro_styles(doc);
    check_inline_edit(doc, container_id)?;
    let scope = enclosing_insertion(doc, container_id);
    let block_parent = scope
        .as_ref()
        .and_then(|scope| scope.other_author_parent(actor));
    let own_block = scope
        .as_ref()
        .filter(|scope| scope.author_id == actor.actor_key);
    let text = match find_reachable_text_or_empty_textblock(doc, container_id)? {
        TextEditTarget::Text { text, .. } => text,
        TextEditTarget::EmptyTextblock { block_map, .. } => {
            if delete_range.start != 0 || delete_range.end != 0 {
                return Err(CoreError::InvalidInput(format!(
                    "delete_range {}..{} out of bounds for empty textblock",
                    delete_range.start, delete_range.end
                )));
            }
            if insert_text.is_empty() {
                return Err(CoreError::InvalidInput(
                    "suggest text edit on empty textblock must insert at least one character"
                        .to_owned(),
                ));
            }
            let Some(ValueOrContainer::Container(Container::List(children))) =
                block_map.get(CHILDREN_KEY)
            else {
                return Err(CoreError::InvalidInput(
                    "empty textblock is missing 'children' list".to_owned(),
                ));
            };
            doc.commit();
            let prev_vv = doc.oplog_vv();
            let insert_char_len = insert_text.chars().count();
            let new_text = children.push_container(LoroText::new())?;
            new_text.insert(0, insert_text)?;
            let id = own_block.map_or(new_sug_id, |scope| scope.id.as_str());
            let meta = make_suggestion_meta(id, actor, ctx.now_ms, block_parent.as_deref());
            new_text.mark(0..insert_char_len, &format!("suggestionInsert:{id}"), meta)?;
            doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
            let update_bytes = doc.export(ExportMode::updates(&prev_vv))?;
            return Ok(SuggestOpResult {
                sug_id: id.to_owned(),
                parent_id: block_parent,
                created_new: own_block.is_none(),
                removed_empty_suggestion: false,
                update_bytes,
            });
        }
    };
    let text_len = text.len_unicode();
    if delete_range.end > text_len {
        return Err(CoreError::InvalidInput(format!(
            "delete_range end {} exceeds text Unicode length {text_len}",
            delete_range.end
        )));
    }

    // Flush any pending local ops so prev_vv isolates strictly this suggest operation.
    doc.commit();
    let prev_vv = doc.oplog_vv();
    let chars = char_attrs_snapshot(&text);
    let insert_char_len = insert_text.chars().count();

    // Case 1: Pure insertion (delete_range is empty).
    if delete_range.is_empty() {
        let pos = delete_range.start;
        let parent_id =
            strictly_enclosing_other_author_insert(&chars, pos, &actor.actor_key).or(block_parent);

        let mut chosen_sug_id = own_block
            .filter(|_| parent_id.is_none())
            .map_or(new_sug_id, |scope| scope.id.as_str())
            .to_owned();
        let mut created_new = chosen_sug_id == new_sug_id;
        let mut resolved_parent = parent_id.clone();

        if ctx.within_window() {
            if let Some(active_id) = &ctx.active_sug_id {
                let active_key = format!("suggestionInsert:{active_id}");
                let matches_neighbor = |idx: usize| -> Option<Option<String>> {
                    let val = chars.get(idx)?.get(&active_key)?;
                    if extract_str_field(val, "authorId") != Some(actor.actor_key.as_str()) {
                        return None;
                    }
                    let neighbor_parent = extract_parent_id(val).ok().flatten();
                    if parent_id.is_some() {
                        if neighbor_parent == parent_id {
                            return Some(neighbor_parent);
                        }
                        return None;
                    }
                    // When not strictly interior to another author's insert, allow coalescing
                    // onto an edge-nested own insertion (carrying parentId from its replacement)
                    // as well as a top-level own insertion (parentId: None).
                    Some(neighbor_parent)
                };

                let neighbor_parent = (pos > 0)
                    .then(|| matches_neighbor(pos - 1))
                    .flatten()
                    .or_else(|| matches_neighbor(pos));

                if let Some(np) = neighbor_parent {
                    chosen_sug_id = active_id.clone();
                    created_new = false;
                    resolved_parent = np;
                }
            }
        }

        text.insert(pos, insert_text)?;
        let meta = make_suggestion_meta(
            &chosen_sug_id,
            actor,
            ctx.now_ms,
            resolved_parent.as_deref(),
        );
        text.mark(
            pos..(pos + insert_char_len),
            &format!("suggestionInsert:{chosen_sug_id}"),
            meta,
        )?;

        doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
        let update_bytes = doc.export(ExportMode::updates(&prev_vv))?;
        return Ok(SuggestOpResult {
            sug_id: chosen_sug_id,
            parent_id: resolved_parent,
            created_new,
            removed_empty_suggestion: false,
            update_bytes,
        });
    }

    // Classify every character in delete_range as either deletable own unaccepted insertion
    // or non-own (baseline / another author's) text.
    let mut own_infos: Vec<Option<(String, Option<String>)>> =
        Vec::with_capacity(delete_range.len());
    let mut all_own = true;
    for idx in delete_range.clone() {
        let info = own_deletable_insertion_info(&chars[idx], &actor.actor_key).filter(|(id, _)| {
            insert_char_len == 0
                || chars[idx]
                    .get(&format!("suggestionInsert:{id}"))
                    .and_then(|mark| extract_str_field(mark, "authorId"))
                    == Some(actor.actor_key.as_str())
        });
        if info.is_none() {
            all_own = false;
        }
        own_infos.push(info);
    }

    // Case 2: Entire delete_range covers ONLY actor's own unaccepted insertion(s) -> edit in place!
    if all_own {
        let first_info = own_infos
            .first()
            .and_then(|x| x.as_ref())
            .expect("non-empty delete_range with all_own");
        let unique_own_ids: BTreeSet<&str> = own_infos
            .iter()
            .filter_map(|x| x.as_ref().map(|(id, _)| id.as_str()))
            .collect();

        let (chosen_sug_id, chosen_parent, created_new) = if unique_own_ids.len() == 1 {
            (first_info.0.clone(), first_info.1.clone(), false)
        } else {
            let parent = strictly_enclosing_other_author_insert_neighbors(
                &chars,
                delete_range.start.checked_sub(1),
                (delete_range.end < chars.len()).then_some(delete_range.end),
                &actor.actor_key,
            )
            .or_else(|| first_info.1.clone());
            (new_sug_id.to_owned(), parent, true)
        };

        text.delete(delete_range.start, delete_range.len())?;
        if insert_char_len > 0 {
            text.insert(delete_range.start, insert_text)?;
            let meta =
                make_suggestion_meta(&chosen_sug_id, actor, ctx.now_ms, chosen_parent.as_deref());
            text.mark(
                delete_range.start..(delete_range.start + insert_char_len),
                &format!("suggestionInsert:{chosen_sug_id}"),
                meta,
            )?;
        }

        doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
        let removed_empty_suggestion =
            insert_char_len == 0 && !doc_contains_suggestion_id(doc, &chosen_sug_id);
        let update_bytes = doc.export(ExportMode::updates(&prev_vv))?;
        return Ok(SuggestOpResult {
            sug_id: chosen_sug_id,
            parent_id: chosen_parent,
            created_new,
            removed_empty_suggestion,
            update_bytes,
        });
    }

    // Case 3: Deleting or replacing baseline / another author's text (possibly mixed with own insertion).
    // Compute contiguous own-insertion sub-ranges (to hard-delete in place) and remaining
    // baseline/other-author sub-ranges (to mark with suggestionDelete).
    let mut own_delete_ranges: Vec<Range<usize>> = Vec::new();
    let mut keep_for_del_mark: Vec<(usize, Option<String>)> = Vec::new();
    for (offset, info) in own_infos.iter().enumerate() {
        let abs_idx = delete_range.start + offset;
        if info.is_some() {
            if let Some(last) = own_delete_ranges.last_mut() {
                if last.end == abs_idx {
                    last.end = abs_idx + 1;
                    continue;
                }
            }
            own_delete_ranges.push(abs_idx..(abs_idx + 1));
        } else {
            let parent = innermost_other_author_insert(&chars[abs_idx], &actor.actor_key)
                .or_else(|| block_parent.clone());
            keep_for_del_mark.push((abs_idx, parent));
        }
    }

    // Determine primary parent_id for the suggestion (taken from the non-own characters;
    // for insertions at the right edge of the deleted span, prefer the enclosing parent at the
    // end of the deleted span or strictly enclosing the insertion boundary).
    let primary_parent_id = keep_for_del_mark
        .last()
        .and_then(|(_, p)| p.clone())
        .or_else(|| keep_for_del_mark.iter().find_map(|(_, p)| p.clone()));

    // Check 5s coalescing ONLY for pure deletions (insert_text is empty, no mixed own deletions,
    // and active_sug_id is an adjacent pure suggestionDelete owned by actor with matching parentId).
    let mut chosen_sug_id = new_sug_id.to_owned();
    let mut created_new = true;
    if insert_char_len == 0 && own_delete_ranges.is_empty() && ctx.within_window() {
        if let Some(active_id) = &ctx.active_sug_id {
            if !text_has_suggestion_insert(&text, active_id) {
                let del_key = format!("suggestionDelete:{active_id}");
                let neighbor_matches = |idx: usize| -> bool {
                    let Some(val) = chars.get(idx).and_then(|m| m.get(&del_key)) else {
                        return false;
                    };
                    extract_str_field(val, "authorId") == Some(actor.actor_key.as_str())
                        && extract_parent_id(val).ok().flatten() == primary_parent_id
                };
                let adjacent = (delete_range.start > 0 && neighbor_matches(delete_range.start - 1))
                    || neighbor_matches(delete_range.end);
                if adjacent {
                    chosen_sug_id = active_id.clone();
                    created_new = false;
                }
            }
        }
    }

    // Delete own-insertion sub-ranges in reverse order so earlier indices stay valid.
    for r in own_delete_ranges.iter().rev() {
        text.delete(r.start, r.len())?;
    }

    // Map kept baseline/other-author indices to their post-own-deletion offsets and group into runs
    // by enclosing parent_id so Invariant 4 holds on every single character.
    let mut mark_runs: Vec<(Range<usize>, Option<String>)> = Vec::new();
    let mut final_right_edge = delete_range.start;
    for (orig_idx, parent) in &keep_for_del_mark {
        let removed_before: usize = own_delete_ranges
            .iter()
            .filter(|r| r.end <= *orig_idx)
            .map(Range::len)
            .sum();
        let adj_idx = orig_idx - removed_before;
        final_right_edge = adj_idx + 1;
        if let Some((last_range, last_parent)) = mark_runs.last_mut() {
            if last_range.end == adj_idx && last_parent == parent {
                last_range.end = adj_idx + 1;
                continue;
            }
        }
        mark_runs.push((adj_idx..(adj_idx + 1), parent.clone()));
    }

    let del_key = format!("suggestionDelete:{chosen_sug_id}");
    for (run_range, run_parent) in &mark_runs {
        let meta = make_suggestion_meta(&chosen_sug_id, actor, ctx.now_ms, run_parent.as_deref());
        mark_deletion(&text, run_range.clone(), &del_key, meta)?;
    }

    // For replacements, insert new text immediately at the right edge of the marked deletion span
    // and explicitly mark it with suggestionInsert:<chosen_sug_id> (ExpandType::None).
    let insert_parent_id = if insert_char_len > 0 {
        let post_chars = char_attrs_snapshot(&text);
        let strict_parent =
            strictly_enclosing_other_author_insert(&post_chars, final_right_edge, &actor.actor_key);
        let resolved_insert_parent = strict_parent.or_else(|| primary_parent_id.clone());
        text.insert(final_right_edge, insert_text)?;
        let ins_meta = make_suggestion_meta(
            &chosen_sug_id,
            actor,
            ctx.now_ms,
            resolved_insert_parent.as_deref(),
        );
        text.mark(
            final_right_edge..(final_right_edge + insert_char_len),
            &format!("suggestionInsert:{chosen_sug_id}"),
            ins_meta,
        )?;
        resolved_insert_parent
    } else {
        primary_parent_id
    };

    doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
    let update_bytes = doc.export(ExportMode::updates(&prev_vv))?;
    Ok(SuggestOpResult {
        sug_id: chosen_sug_id,
        parent_id: insert_parent_id,
        created_new,
        removed_empty_suggestion: false,
        update_bytes,
    })
}

/// Deterministically builds a Suggest-mode formatting proposal (`suggestionFormat:<sug_id>:<mark_type>`),
/// commits with origin `"sys:suggest"`, and returns incremental Loro update bytes.
#[allow(clippy::too_many_arguments)]
pub fn build_suggest_format_edit(
    doc: &LoroDoc,
    container_id: &ContainerID,
    range: Range<usize>,
    mark_type: &str,
    mark_attrs: Option<JsonValue>,
    op: FormatOp,
    actor: &VerifiedActor,
    new_sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    validate_actor_can_suggest(actor)?;
    validate_sug_id(new_sug_id)?;

    if !ALLOWED_CONTENT_MARKS.contains(&mark_type) {
        return Err(CoreError::InvalidInput(format!(
            "mark_type '{mark_type}' is not an allowed GFM content mark"
        )));
    }
    if range.start >= range.end {
        return Err(CoreError::InvalidInput(format!(
            "format suggestion range {}..{} must be non-empty",
            range.start, range.end
        )));
    }

    if mark_type == "link" && op == FormatOp::Add {
        let href = mark_attrs
            .as_ref()
            .and_then(JsonValue::as_object)
            .and_then(|o| o.get("href"))
            .and_then(JsonValue::as_str);
        match href {
            Some(h) if !h.trim().is_empty() && is_safe_link_href(h) => {}
            Some(h) => {
                return Err(CoreError::Schema(crate::SchemaError::UnsafeLinkHref(
                    h.to_owned(),
                )));
            }
            None => {
                return Err(CoreError::Schema(crate::SchemaError::UnsafeLinkHref(
                    "<link format suggestion missing string href>".to_owned(),
                )));
            }
        }
    }

    configure_loro_styles(doc);
    check_inline_edit(doc, container_id)?;
    let (text, owner_node_name) = find_reachable_text(doc, container_id)?;
    if owner_node_name == "codeBlock" {
        return Err(CoreError::InvalidInput(
            "formatting suggestions are not permitted inside codeBlock".to_owned(),
        ));
    }
    let text_len = text.len_unicode();
    if range.end > text_len {
        return Err(CoreError::InvalidInput(format!(
            "format range end {} exceeds text Unicode length {text_len}",
            range.end
        )));
    }

    doc.commit();
    let prev_vv = doc.oplog_vv();
    let chars = char_attrs_snapshot(&text);
    let block_parent =
        enclosing_insertion(doc, container_id).and_then(|scope| scope.other_author_parent(actor));

    // Group sub-ranges by enclosing other-author suggestionInsert parent_id.
    let mut mark_runs: Vec<(Range<usize>, Option<String>)> = Vec::new();
    for idx in range.clone() {
        let parent = innermost_other_author_insert(&chars[idx], &actor.actor_key)
            .or_else(|| block_parent.clone());
        if let Some((last_r, last_p)) = mark_runs.last_mut() {
            if last_r.end == idx && last_p == &parent {
                last_r.end = idx + 1;
                continue;
            }
        }
        mark_runs.push((idx..(idx + 1), parent));
    }

    let fmt_key = format!("suggestionFormat:{new_sug_id}:{mark_type}");
    for (run_range, run_parent) in &mark_runs {
        let meta = make_suggestion_format_meta(
            new_sug_id,
            actor,
            now_ms,
            run_parent.as_deref(),
            op,
            mark_type,
            mark_attrs.as_ref(),
        );
        text.mark(run_range.clone(), &fmt_key, meta)?;
    }

    let primary_parent = mark_runs.iter().find_map(|(_, p)| p.clone());
    doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
    let update_bytes = doc.export(ExportMode::updates(&prev_vv))?;
    Ok(SuggestOpResult {
        sug_id: new_sug_id.to_owned(),
        parent_id: primary_parent,
        created_new: true,
        removed_empty_suggestion: false,
        update_bytes,
    })
}

/// Withdraws `actor`'s own unaccepted suggestion `sug_id` across `"doc"`, deleting its
/// `suggestionInsert:<sug_id>` spans and unmarking its `suggestionDelete:<sug_id>` /
/// `suggestionFormat:<sug_id>:*` marks. Refuses if `sug_id` belongs to another author or
/// carries nested suggestions by another author.
pub fn withdraw_own_suggestion(
    doc: &LoroDoc,
    sug_id: &str,
    actor: &VerifiedActor,
) -> Result<Vec<u8>, CoreError> {
    validate_actor_can_suggest(actor)?;
    validate_sug_id(sug_id)?;

    configure_loro_styles(doc);
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.is_empty() {
        return Err(CoreError::InvalidInput(
            "document root 'doc' is uninitialized".to_owned(),
        ));
    }

    doc.commit();
    let prev_vv = doc.oplog_vv();

    // Two-phase atomic execution: validate and dry-run on a fork first so a permission or
    // nesting failure on a later span/block never leaves partial uncommitted ops on `doc`.
    let scratch = doc.fork();
    configure_loro_styles(&scratch);
    let scratch_root = scratch.get_map(ROOT_DOC_KEY);
    let mut dry_matched = false;
    withdraw_in_node(&scratch_root, sug_id, actor, &mut dry_matched, 0)?;
    if !dry_matched {
        return Err(CoreError::InvalidInput(format!(
            "suggestion '{sug_id}' was not found in document"
        )));
    }

    let mut matched = false;
    withdraw_in_node(&root, sug_id, actor, &mut matched, 0)?;

    doc.commit_with(CommitOptions::new().origin("suggestion:withdraw"));
    Ok(doc.export(ExportMode::updates(&prev_vv))?)
}

fn withdraw_in_node(
    map: &LoroMap,
    sug_id: &str,
    actor: &VerifiedActor,
    matched: &mut bool,
    depth: usize,
) -> Result<(), CoreError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Ok(());
    }

    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(());
    };

    let mut block_indices_to_delete: Vec<usize> = Vec::new();
    for idx in 0..children.len() {
        match children.get(idx) {
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                if withdraw_in_text(&text, sug_id, actor)? {
                    *matched = true;
                }
            }
            Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                let mut delete_this_block = false;
                if let Some(ValueOrContainer::Container(Container::Map(attrs))) =
                    child_map.get(ATTRIBUTES_KEY)
                {
                    if let Some(ValueOrContainer::Value(val)) = attrs.get("suggestionBlock") {
                        if extract_str_field(&val, "id") == Some(sug_id) {
                            if !owned_mark(&val, &actor.actor_key) {
                                return Err(CoreError::PermissionDenied(format!(
                                    "cannot withdraw suggestionBlock '{sug_id}' owned by another author"
                                )));
                            }
                            *matched = true;
                            if matches!(extract_str_field(&val, "op"), Some("insert" | "split")) {
                                if !subtree_is_deletable_by(&child_map, &actor.actor_key, 0) {
                                    return Err(CoreError::PermissionDenied(format!(
                                        "cannot withdraw inserted block '{sug_id}' containing another author's edits"
                                    )));
                                }
                                delete_this_block = true;
                            } else {
                                attrs.delete("suggestionBlock")?;
                            }
                        }
                    }
                }
                if delete_this_block {
                    block_indices_to_delete.push(idx);
                } else {
                    withdraw_in_node(&child_map, sug_id, actor, matched, depth + 1)?;
                }
            }
            _ => {}
        }
    }

    for idx in block_indices_to_delete.into_iter().rev() {
        children.delete(idx, 1)?;
    }
    Ok(())
}

fn withdraw_in_text(
    text: &LoroText,
    sug_id: &str,
    actor: &VerifiedActor,
) -> Result<bool, CoreError> {
    let ins_key = format!("suggestionInsert:{sug_id}");
    let del_key = format!("suggestionDelete:{sug_id}");
    let fmt_prefix = format!("suggestionFormat:{sug_id}:");

    let chars = char_attrs_snapshot(text);
    let mut delete_spans: Vec<Range<usize>> = Vec::new();
    let mut matched = false;

    for (idx, attrs) in chars.iter().enumerate() {
        if let Some(val) = attrs.get(&ins_key) {
            if !owned_mark(val, &actor.actor_key) {
                return Err(CoreError::PermissionDenied(format!(
                    "cannot withdraw suggestionInsert '{sug_id}' owned by another author"
                )));
            }
            if own_deletable_insertion_info(attrs, &actor.actor_key).is_none() {
                return Err(CoreError::PermissionDenied(format!(
                    "cannot withdraw suggestionInsert '{sug_id}' while another author has nested edits attached"
                )));
            }
            matched = true;
            if let Some(last) = delete_spans.last_mut() {
                if last.end == idx {
                    last.end = idx + 1;
                    continue;
                }
            }
            delete_spans.push(idx..(idx + 1));
        }
    }

    for span in delete_spans.into_iter().rev() {
        text.delete(span.start, span.len())?;
    }

    // Re-read remaining characters to unmark suggestionDelete and suggestionFormat keys.
    let post_chars = char_attrs_snapshot(text);
    let mut unmark_ranges: BTreeMap<String, Vec<Range<usize>>> = BTreeMap::new();
    for (idx, attrs) in post_chars.iter().enumerate() {
        for (k, v) in attrs {
            if k == &del_key || k.starts_with(&fmt_prefix) {
                if !owned_mark(v, &actor.actor_key) {
                    return Err(CoreError::PermissionDenied(format!(
                        "cannot withdraw suggestion mark '{k}' owned by another author"
                    )));
                }
                matched = true;
                let spans = unmark_ranges.entry(k.clone()).or_default();
                if let Some(last) = spans.last_mut() {
                    if last.end == idx {
                        last.end = idx + 1;
                        continue;
                    }
                }
                spans.push(idx..(idx + 1));
            }
        }
    }

    for (key, spans) in unmark_ranges {
        for span in spans {
            text.unmark(span, &key)?;
        }
    }

    Ok(matched)
}

// ============================================================================
// Server Shadow/Fork Validator (`validate_suggest_update`)
// ============================================================================

#[derive(Debug, Clone)]
struct InsertionScope {
    id: String,
    author_id: String,
}

impl InsertionScope {
    fn from_node(node: &LoroMap) -> Option<Self> {
        let meta = block_suggestion(node)?;
        if !block_op(&meta)?.is_insertion() {
            return None;
        }
        Some(Self {
            id: extract_str_field(&meta, "id")?.to_owned(),
            author_id: extract_str_field(&meta, "authorId")?.to_owned(),
        })
    }

    fn other_author_parent(&self, actor: &VerifiedActor) -> Option<String> {
        (self.author_id != actor.actor_key).then(|| self.id.clone())
    }
}

fn enclosing_insertion(doc: &LoroDoc, id: &ContainerID) -> Option<InsertionScope> {
    doc.get_path_to_container(id)?
        .iter()
        .rev()
        .find_map(|(id, _)| match doc.get_container(id.clone()) {
            Some(Container::Map(node)) => InsertionScope::from_node(&node),
            _ => None,
        })
}

fn has_pending_source(doc: &LoroDoc, id: &ContainerID) -> bool {
    doc.get_path_to_container(id).is_some_and(|path| {
        path.iter()
            .any(|(id, _)| match doc.get_container(id.clone()) {
                Some(Container::Map(node)) => block_suggestion(&node)
                    .and_then(|meta| block_op(&meta))
                    .is_some_and(|op| !op.is_insertion()),
                _ => false,
            })
    })
}

fn check_inline_edit(doc: &LoroDoc, id: &ContainerID) -> Result<(), CoreError> {
    if has_pending_source(doc, id) {
        return Err(CoreError::InvalidInput(
            "block has a pending structural suggestion".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum ContainerRole {
    DocRootMap,
    NodeMap,
    NodeAttrsMap {
        owner_node_id: ContainerID,
        #[allow(dead_code)]
        owner_node_name: String,
    },
    NodeChildrenList {
        owner_node_name: String,
        insertion: Option<InsertionScope>,
    },
    Text {
        owner_node_name: String,
        insertion: Option<InsertionScope>,
    },
}

enum OwnedDiff {
    Text(Vec<TextDelta>),
    List(Vec<ListDiffItem>),
    Map(Vec<(String, Option<ValueOrContainer>)>),
    Other,
}

fn collect_reachable_containers(doc: &LoroDoc) -> HashMap<ContainerID, ContainerRole> {
    let mut map = HashMap::new();
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.is_empty() {
        return map;
    }
    map.insert(root.id(), ContainerRole::DocRootMap);
    collect_node_containers(&root, &mut map, None, 0);
    map
}

fn collect_node_containers(
    node_map: &LoroMap,
    out: &mut HashMap<ContainerID, ContainerRole>,
    inherited: Option<&InsertionScope>,
    depth: usize,
) {
    if depth > MAX_SCHEMA_DEPTH {
        return;
    }
    let node_name = read_node_name(node_map).unwrap_or_default();
    let owner_id = node_map.id();
    let scope = InsertionScope::from_node(node_map);
    let insertion = scope.as_ref().or(inherited);
    if depth > 0 {
        out.insert(owner_id.clone(), ContainerRole::NodeMap);
    }

    if let Some(ValueOrContainer::Container(Container::Map(attrs))) = node_map.get(ATTRIBUTES_KEY) {
        out.insert(
            attrs.id(),
            ContainerRole::NodeAttrsMap {
                owner_node_id: owner_id.clone(),
                owner_node_name: node_name.clone(),
            },
        );
    }

    if let Some(ValueOrContainer::Container(Container::List(children))) = node_map.get(CHILDREN_KEY)
    {
        out.insert(
            children.id(),
            ContainerRole::NodeChildrenList {
                owner_node_name: node_name.clone(),
                insertion: insertion.cloned(),
            },
        );
        for idx in 0..children.len() {
            match children.get(idx) {
                Some(ValueOrContainer::Container(Container::Text(text))) => {
                    out.insert(
                        text.id(),
                        ContainerRole::Text {
                            owner_node_name: node_name.clone(),
                            insertion: insertion.cloned(),
                        },
                    );
                }
                Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                    collect_node_containers(&child_map, out, insertion, depth + 1);
                }
                _ => {}
            }
        }
    }
}

fn node_is_own_inserted_block(node_map: &LoroMap, actor_key: &str) -> bool {
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = node_map.get(ATTRIBUTES_KEY)
    else {
        return false;
    };
    let Some(ValueOrContainer::Value(val)) = attrs.get("suggestionBlock") else {
        return false;
    };
    matches!(extract_str_field(&val, "op"), Some("insert" | "split")) && owned_mark(&val, actor_key)
}

fn subtree_is_deletable_by(node_map: &LoroMap, actor_key: &str, depth: usize) -> bool {
    if depth > MAX_SCHEMA_DEPTH {
        return false;
    }
    if let Some(ValueOrContainer::Container(Container::Map(attrs))) = node_map.get(ATTRIBUTES_KEY) {
        if let Some(ValueOrContainer::Value(val)) = attrs.get("suggestionBlock") {
            if is_active_mark_value(&val) && !owned_mark(&val, actor_key) {
                return false;
            }
        }
    }
    let Some(ValueOrContainer::Container(Container::List(children))) = node_map.get(CHILDREN_KEY)
    else {
        return true;
    };
    for idx in 0..children.len() {
        match children.get(idx) {
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                let chars = char_attrs_snapshot(&text);
                if chars
                    .iter()
                    .any(|c| own_deletable_insertion_info(c, actor_key).is_none())
                {
                    return false;
                }
            }
            Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                if !subtree_is_deletable_by(&child_map, actor_key, depth + 1) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn validate_suggestion_actor_meta(
    val: &LoroValue,
    expected_id: &str,
    actor: &VerifiedActor,
    kind: &str,
) -> Result<(), SuggestViolation> {
    let LoroValue::Map(map) = val else {
        return Err(SuggestViolation::SpoofedAttribution(format!(
            "{kind} '{expected_id}' metadata must be a map"
        )));
    };
    if expected_id.is_empty() || expected_id.contains(':') {
        return Err(SuggestViolation::UnauthorizedMarkChange(format!(
            "invalid {kind} id '{expected_id}'"
        )));
    }
    match map.get("id") {
        Some(LoroValue::String(id)) if id.as_str() == expected_id => {}
        _ => {
            return Err(SuggestViolation::SpoofedAttribution(format!(
                "{kind} metadata id does not match key '{expected_id}'"
            )));
        }
    }
    match map.get("authorId") {
        Some(LoroValue::String(aid)) if aid.as_str() == actor.actor_key => {}
        other => {
            return Err(SuggestViolation::SpoofedAttribution(format!(
                "{kind} '{expected_id}' authorId {other:?} does not match verified actor '{}'",
                actor.actor_key
            )));
        }
    }
    match map.get("authorName") {
        Some(LoroValue::String(name)) if name.as_str() == actor.display_name => {}
        other => {
            return Err(SuggestViolation::SpoofedAttribution(format!(
                "{kind} '{expected_id}' authorName {other:?} does not match verified actor '{}'",
                actor.display_name
            )));
        }
    }
    if extract_parent_id(val)
        .map_err(SuggestViolation::InvalidNestedParent)?
        .as_deref()
        == Some(expected_id)
    {
        return Err(SuggestViolation::InvalidNestedParent(format!(
            "{kind} '{expected_id}' cannot be its own parent"
        )));
    }
    if !has_valid_timestamp(val) {
        return Err(SuggestViolation::UnauthorizedMarkChange(format!(
            "{kind} '{expected_id}' is missing numeric createdAt"
        )));
    }
    Ok(())
}

fn validate_suggestion_format_meta(
    val: &LoroValue,
    expected_id: &str,
    expected_mark_type: &str,
    actor: &VerifiedActor,
) -> Result<(), SuggestViolation> {
    validate_suggestion_actor_meta(val, expected_id, actor, "suggestionFormat")?;
    if !ALLOWED_CONTENT_MARKS.contains(&expected_mark_type) {
        return Err(SuggestViolation::UnauthorizedMarkChange(format!(
            "suggestionFormat '{expected_id}' targets disallowed mark '{expected_mark_type}'"
        )));
    }
    let LoroValue::Map(map) = val else {
        unreachable!("validated above");
    };
    let op = match map.get("op") {
        Some(LoroValue::String(s)) if s.as_str() == "add" || s.as_str() == "remove" => s.as_str(),
        other => {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "suggestionFormat '{expected_id}' has invalid op {other:?}"
            )));
        }
    };
    match map.get("markType") {
        Some(LoroValue::String(mt)) if mt.as_str() == expected_mark_type => {}
        other => {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "suggestionFormat '{expected_id}' markType {other:?} mismatches key '{expected_mark_type}'"
            )));
        }
    }
    if expected_mark_type == "link" && op == "add" {
        let href_ok = match map.get("markAttrs") {
            Some(LoroValue::Map(attrs)) => match attrs.get("href") {
                Some(LoroValue::String(href)) => {
                    !href.trim().is_empty() && is_safe_link_href(href.as_str())
                }
                _ => false,
            },
            _ => false,
        };
        if !href_ok {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "suggestionFormat '{expected_id}' for link add requires safe markAttrs.href"
            )));
        }
    }
    Ok(())
}

fn validate_suggestion_block_meta(
    val: &LoroValue,
    actor: &VerifiedActor,
    allowed_ops: &[&str],
    expected_parent: Option<&str>,
) -> Result<String, SuggestViolation> {
    let Some(id) = extract_str_field(val, "id") else {
        return Err(SuggestViolation::UnauthorizedBlockMutation(
            "suggestionBlock missing string 'id'".to_owned(),
        ));
    };
    validate_suggestion_actor_meta(val, id, actor, "suggestionBlock")?;
    if extract_parent_id(val)
        .map_err(SuggestViolation::InvalidNestedParent)?
        .as_deref()
        != expected_parent
    {
        return Err(SuggestViolation::InvalidNestedParent(format!(
            "structural proposal must have parentId {expected_parent:?}"
        )));
    }
    let op = extract_str_field(val, "op").unwrap_or("");
    if !allowed_ops.contains(&op) {
        return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
            "suggestionBlock op '{op}' is not permitted here (allowed: {allowed_ops:?})"
        )));
    }
    Ok(id.to_owned())
}

/// Validates a CRDT update sent by a `Suggest`-role peer against `baseline_doc` using a hot
/// `suggest_shadow` fork. Enforces all 4 strict Suggest invariants plus GFM schema and
/// `max_doc_bytes`. Always clears `*suggest_shadow = None` on ANY error.
pub fn validate_suggest_update(
    baseline_doc: &LoroDoc,
    suggest_shadow: &mut Option<LoroDoc>,
    update_bytes: &[u8],
    actor: &VerifiedActor,
    max_doc_bytes: usize,
) -> Result<ValidatedSuggestDelta, SuggestViolation> {
    validate_suggest_update_with_size_hint(
        baseline_doc,
        suggest_shadow,
        update_bytes,
        actor,
        max_doc_bytes,
        None,
    )
}

/// Like [`validate_suggest_update`], but accepts an optional `approx_snapshot_bytes` upper-bound
/// hint from the caller (`DocRoomActor`) so exact `ExportMode::Snapshot` sizing only runs when
/// `approx_snapshot_bytes + 3 * update_bytes.len() + 4096 > max_doc_bytes`, preserving
/// $O(|\Delta|)$ validation on the happy path while returning exact snapshot size whenever measured.
pub fn validate_suggest_update_with_size_hint(
    baseline_doc: &LoroDoc,
    suggest_shadow: &mut Option<LoroDoc>,
    update_bytes: &[u8],
    actor: &VerifiedActor,
    max_doc_bytes: usize,
    approx_snapshot_bytes: Option<usize>,
) -> Result<ValidatedSuggestDelta, SuggestViolation> {
    if !actor.role.can_suggest() {
        *suggest_shadow = None;
        return Err(SuggestViolation::PermissionDenied(format!(
            "role {:?} is not allowed to submit Suggest updates",
            actor.role
        )));
    }
    if update_bytes.len() > max_doc_bytes {
        *suggest_shadow = None;
        return Err(SuggestViolation::DocTooLarge {
            size: update_bytes.len(),
            max: max_doc_bytes,
        });
    }

    let shadow = suggest_shadow.get_or_insert_with(|| {
        let forked = baseline_doc.fork();
        configure_loro_styles(&forked);
        forked
    });

    let captured: Arc<Mutex<Vec<(ContainerID, OwnedDiff)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_cb = Arc::clone(&captured);
    let sub = shadow.subscribe_root(Arc::new(move |event| {
        let mut guard = captured_cb.lock().unwrap_or_else(|e| e.into_inner());
        for cd in event.events {
            let owned = match cd.diff {
                Diff::Text(deltas) => OwnedDiff::Text(deltas),
                Diff::List(items) => OwnedDiff::List(items),
                Diff::Map(map_delta) => OwnedDiff::Map(
                    map_delta
                        .updated
                        .into_iter()
                        .map(|(k, v)| (k.into_owned(), v))
                        .collect(),
                ),
                _ => OwnedDiff::Other,
            };
            guard.push((cd.target.clone(), owned));
        }
    }));

    let import_res = shadow.import(update_bytes);
    drop(sub);

    if let Err(err) = import_res {
        *suggest_shadow = None;
        return Err(SuggestViolation::MalformedUpdate(err.to_string()));
    }

    let result = validate_captured_diffs(
        baseline_doc,
        shadow,
        &captured.lock().unwrap_or_else(|e| e.into_inner()),
        actor,
        update_bytes.len(),
        max_doc_bytes,
        approx_snapshot_bytes,
    );

    if result.is_err() {
        *suggest_shadow = None;
    }
    result
}

fn validate_captured_diffs(
    baseline_doc: &LoroDoc,
    shadow: &LoroDoc,
    captured: &[(ContainerID, OwnedDiff)],
    actor: &VerifiedActor,
    update_len: usize,
    max_doc_bytes: usize,
    approx_snapshot_bytes: Option<usize>,
) -> Result<ValidatedSuggestDelta, SuggestViolation> {
    validate_doc_schema(shadow)?;

    let needs_exact_size = match approx_snapshot_bytes {
        None => true,
        Some(approx) => {
            approx.saturating_add(update_len.saturating_mul(3).saturating_add(4096)) > max_doc_bytes
        }
    };
    let exact_snapshot_bytes = if needs_exact_size {
        let snap = shadow
            .export(ExportMode::Snapshot)
            .map_err(|e| SuggestViolation::MalformedUpdate(e.to_string()))?;
        if snap.len() > max_doc_bytes {
            return Err(SuggestViolation::DocTooLarge {
                size: snap.len(),
                max: max_doc_bytes,
            });
        }
        Some(snap.len())
    } else {
        None
    };

    let baseline_reachable = collect_reachable_containers(baseline_doc);
    let shadow_reachable = collect_reachable_containers(shadow);

    let mut structural = StructuralValidation {
        shadow,
        baseline_reachable: &baseline_reachable,
        groups: HashMap::new(),
    };
    let mut touched_ids: BTreeSet<String> = BTreeSet::new();
    let mut validated_new_containers: HashSet<ContainerID> = HashSet::new();
    let mut deleted_baseline_containers: HashSet<ContainerID> = HashSet::new();
    let mut deferred_new_diffs: Vec<&ContainerID> = Vec::new();

    for (cid, diff) in captured {
        if matches!(diff, OwnedDiff::Other) {
            return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                "unsupported container diff type on '{cid}'"
            )));
        }

        let Some(base_role) = baseline_reachable.get(cid) else {
            // Container did not exist in baseline_doc. It MUST be reachable in shadow AND
            // validated via a parent ListDiffItem::Insert walk.
            if !shadow_reachable.contains_key(cid) {
                return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                    "diff targets container '{cid}' unreachable from root 'doc'"
                )));
            }
            deferred_new_diffs.push(cid);
            continue;
        };

        match (base_role, diff) {
            (
                ContainerRole::Text {
                    owner_node_name,
                    insertion,
                },
                OwnedDiff::Text(deltas),
            ) => {
                validate_existing_text_diff(
                    baseline_doc,
                    shadow,
                    cid,
                    owner_node_name,
                    insertion.as_ref(),
                    deltas,
                    actor,
                    &mut touched_ids,
                )?;
            }
            (
                ContainerRole::NodeChildrenList {
                    owner_node_name,
                    insertion,
                },
                OwnedDiff::List(items),
            ) => {
                validate_existing_list_diff(
                    baseline_doc,
                    shadow,
                    cid,
                    owner_node_name,
                    insertion.as_ref(),
                    items,
                    actor,
                    &mut touched_ids,
                    &mut validated_new_containers,
                    &mut deleted_baseline_containers,
                )?;
            }
            (ContainerRole::DocRootMap, OwnedDiff::Map(_)) => {
                return Err(SuggestViolation::UnauthorizedBlockMutation(
                    "Suggest role cannot mutate root 'doc' map".to_owned(),
                ));
            }
            (ContainerRole::NodeMap, OwnedDiff::Map(updated)) => {
                let base_map = baseline_doc.get_map(cid.clone());
                if !node_is_own_inserted_block(&base_map, &actor.actor_key) {
                    return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                        "Suggest role cannot mutate pre-existing block map '{cid}' (keys: {:?})",
                        updated.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>()
                    )));
                }
                for (key, _) in updated {
                    if key != NODE_NAME_KEY {
                        return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                            "Suggest role cannot mutate structural key '{key}' on block map '{cid}'"
                        )));
                    }
                }
                if !subtree_is_deletable_by(&base_map, &actor.actor_key, 0) {
                    return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                        "Suggest role cannot mutate nodeName on block '{cid}' containing another author's edits"
                    )));
                }
                if let Some(ValueOrContainer::Container(Container::Map(base_attrs))) =
                    base_map.get(ATTRIBUTES_KEY)
                {
                    if let Some(ValueOrContainer::Value(sb)) = base_attrs.get("suggestionBlock") {
                        if extract_str_field(&sb, "op") == Some("split") {
                            let new_name = read_node_name(&shadow.get_map(cid.clone()))?;
                            if !is_textblock_node_name(&new_name) {
                                return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                                    "Suggest role cannot change split block '{cid}' to non-textblock '{new_name}'"
                                )));
                            }
                        }
                    }
                }
            }
            (ContainerRole::NodeAttrsMap { owner_node_id, .. }, OwnedDiff::Map(updated)) => {
                validate_existing_attrs_diff(
                    baseline_doc,
                    cid,
                    owner_node_id,
                    &mut structural,
                    updated,
                    actor,
                    &mut touched_ids,
                )?;
            }
            _ => {
                return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                    "unexpected diff kind for container '{cid}'"
                )));
            }
        }
    }

    // Verify every diff on a newly created container belongs to a validated newly inserted subtree.
    for new_cid in deferred_new_diffs {
        if !validated_new_containers.contains(new_cid) {
            return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                "container '{new_cid}' was modified outside any validated block insertion"
            )));
        }
    }

    // Verify no pre-existing reachable container was silently detached outside a validated deletion.
    for cid in baseline_reachable.keys() {
        if !shadow_reachable.contains_key(cid) && !deleted_baseline_containers.contains(cid) {
            return Err(SuggestViolation::UnauthorizedDeletion(format!(
                "container '{cid}' became unreachable without validated deletion"
            )));
        }
    }

    // Verify no newly reachable container was smuggled in outside a validated insertion.
    for cid in shadow_reachable.keys() {
        if !baseline_reachable.contains_key(cid) && !validated_new_containers.contains(cid) {
            return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                "container '{cid}' became reachable without validated insertion"
            )));
        }
    }

    if let Some(id) = crate::resolution::foreign_suggestion_id(
        baseline_doc,
        shadow,
        &touched_ids,
        &actor.actor_key,
    ) {
        return Err(SuggestViolation::SpoofedAttribution(format!(
            "suggestion '{id}' already belongs to another author"
        )));
    }

    Ok(ValidatedSuggestDelta {
        touched_suggestion_ids: touched_ids.into_iter().collect(),
        exact_snapshot_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_existing_text_diff(
    baseline_doc: &LoroDoc,
    shadow: &LoroDoc,
    cid: &ContainerID,
    owner_node_name: &str,
    insertion: Option<&InsertionScope>,
    deltas: &[TextDelta],
    actor: &VerifiedActor,
    touched_ids: &mut BTreeSet<String>,
) -> Result<(), SuggestViolation> {
    let base_text = baseline_doc.get_text(cid.clone());
    let shadow_text = shadow.get_text(cid.clone());
    let base_chars = char_attrs_snapshot(&base_text);
    let shadow_chars = char_attrs_snapshot(&shadow_text);
    let block_parent = insertion.and_then(|scope| scope.other_author_parent(actor));
    let pending_source = has_pending_source(baseline_doc, cid) || has_pending_source(shadow, cid);

    let mut base_pos = 0usize;
    let mut shadow_pos = 0usize;
    let mut left_surviving_idx: Option<usize> = None;
    let mut last_deleted_span: Option<Range<usize>> = None;

    for item in deltas {
        match item {
            TextDelta::Retain { retain, attributes } => {
                if base_pos + retain > base_chars.len() || shadow_pos + retain > shadow_chars.len()
                {
                    return Err(SuggestViolation::MalformedUpdate(format!(
                        "text retain out of bounds on '{cid}'"
                    )));
                }
                if attributes.is_some() {
                    for offset in 0..*retain {
                        let b_attrs = &base_chars[base_pos + offset];
                        let s_attrs = &shadow_chars[shadow_pos + offset];
                        if pending_source
                            && s_attrs
                                .iter()
                                .any(|(key, value)| b_attrs.get(key) != Some(value))
                        {
                            return Err(pending_source_violation());
                        }
                        validate_retained_char_attr_diff(
                            b_attrs,
                            s_attrs,
                            owner_node_name,
                            block_parent.as_deref(),
                            actor,
                            touched_ids,
                        )?;
                    }
                }
                if *retain > 0 {
                    left_surviving_idx = Some(base_pos + retain - 1);
                    last_deleted_span = None;
                }
                base_pos += retain;
                shadow_pos += retain;
            }
            TextDelta::Delete { delete } => {
                if base_pos + delete > base_chars.len() {
                    return Err(SuggestViolation::MalformedUpdate(format!(
                        "text delete out of bounds on '{cid}'"
                    )));
                }
                for offset in 0..*delete {
                    let b_attrs = &base_chars[base_pos + offset];
                    let Some((own_id, _)) = own_deletable_insertion_info(b_attrs, &actor.actor_key)
                    else {
                        return Err(SuggestViolation::UnauthorizedDeletion(format!(
                            "Suggest actor '{}' attempted raw deletion of baseline or another author's character at offset {}",
                            actor.actor_key,
                            base_pos + offset
                        )));
                    };
                    touched_ids.insert(own_id);
                }
                let del_start = base_pos;
                let del_end = base_pos + delete;
                if *delete > 0 {
                    last_deleted_span = Some(match last_deleted_span {
                        Some(prev) if prev.end == del_start => prev.start..del_end,
                        _ => del_start..del_end,
                    });
                }
                base_pos = del_end;
            }
            TextDelta::Insert { insert, .. } => {
                if pending_source {
                    return Err(pending_source_violation());
                }
                let char_len = insert.chars().count();
                if shadow_pos + char_len > shadow_chars.len() {
                    return Err(SuggestViolation::MalformedUpdate(format!(
                        "text insert out of bounds on '{cid}'"
                    )));
                }
                let right_surviving_idx = (base_pos < base_chars.len()).then_some(base_pos);
                for offset in 0..char_len {
                    let s_attrs = &shadow_chars[shadow_pos + offset];
                    validate_inserted_char_attrs(
                        &base_chars,
                        left_surviving_idx,
                        right_surviving_idx,
                        last_deleted_span.as_ref(),
                        base_pos,
                        owner_node_name,
                        block_parent.as_deref(),
                        s_attrs,
                        actor,
                        touched_ids,
                    )?;
                }
                shadow_pos += char_len;
            }
        }
    }

    Ok(())
}

fn validate_retained_char_attr_diff(
    base_attrs: &BTreeMap<String, LoroValue>,
    shadow_attrs: &BTreeMap<String, LoroValue>,
    owner_node_name: &str,
    block_parent: Option<&str>,
    actor: &VerifiedActor,
    touched_ids: &mut BTreeSet<String>,
) -> Result<(), SuggestViolation> {
    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for k in base_attrs.keys() {
        all_keys.insert(k.as_str());
    }
    for k in shadow_attrs.keys() {
        all_keys.insert(k.as_str());
    }

    for key in all_keys {
        let old_val = base_attrs.get(key);
        let new_val = shadow_attrs.get(key);
        if old_val == new_val {
            continue;
        }

        // Case 1: Mark was removed/cleared on a retained pre-existing character.
        let Some(nv) = new_val else {
            let Some(ov) = old_val else {
                continue;
            };
            if ALLOWED_CONTENT_MARKS.contains(&key) {
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "Suggest role cannot strip committed content mark '{key}'"
                )));
            }
            if key.starts_with("suggestionInsert:") {
                // Unmarking suggestionInsert without deleting the character would self-accept it
                // (or accept another author's suggestion)!
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "Suggest role cannot unmark '{key}' on retained text"
                )));
            }
            if let Some(sug_id) = key.strip_prefix("suggestionDelete:").or_else(|| {
                key.strip_prefix("suggestionFormat:")
                    .and_then(|r| r.split_once(':').map(|(id, _)| id))
            }) {
                if !owned_mark(ov, &actor.actor_key) {
                    return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                        "Suggest actor '{}' cannot remove another author's mark '{key}'",
                        actor.actor_key
                    )));
                }
                touched_ids.insert(sug_id.to_owned());
                continue;
            }
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "Suggest role cannot remove mark '{key}'"
            )));
        };

        // Case 2: Mark was added or modified on a retained pre-existing character.
        if ALLOWED_CONTENT_MARKS.contains(&key) {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "Suggest role cannot directly mutate committed content mark '{key}'"
            )));
        }
        if key.starts_with("suggestionInsert:") {
            // Adding suggestionInsert onto pre-existing characters enables a 2-step bypass
            // (wrap baseline as own insertion, then delete it), and mutating existing
            // suggestionInsert metadata is also disallowed.
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "Suggest role cannot add or modify '{key}' on pre-existing characters"
            )));
        }
        if let Some(ov) = old_val {
            if extract_str_field(ov, "authorId") != Some(actor.actor_key.as_str()) {
                return Err(SuggestViolation::SpoofedAttribution(format!(
                    "Suggest actor '{}' cannot overwrite another author's mark '{key}'",
                    actor.actor_key
                )));
            }
        }

        let expected_parent = innermost_other_author_insert(base_attrs, &actor.actor_key)
            .or_else(|| block_parent.map(str::to_owned));
        let actual_parent = extract_parent_id(nv).map_err(SuggestViolation::InvalidNestedParent)?;

        if let Some(sug_id) = key.strip_prefix("suggestionDelete:") {
            validate_suggestion_actor_meta(nv, sug_id, actor, "suggestionDelete")?;
            if actual_parent != expected_parent {
                return Err(SuggestViolation::InvalidNestedParent(format!(
                    "suggestionDelete '{sug_id}' has parentId {actual_parent:?}, expected {expected_parent:?}"
                )));
            }
            touched_ids.insert(sug_id.to_owned());
        } else if let Some(rest) = key.strip_prefix("suggestionFormat:") {
            if owner_node_name == "codeBlock" {
                return Err(SuggestViolation::UnauthorizedMarkChange(
                    "suggestionFormat is not permitted inside codeBlock".to_owned(),
                ));
            }
            let Some((sug_id, target_mark)) = rest.split_once(':') else {
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "malformed suggestionFormat key '{key}'"
                )));
            };
            validate_suggestion_format_meta(nv, sug_id, target_mark, actor)?;
            if actual_parent != expected_parent {
                return Err(SuggestViolation::InvalidNestedParent(format!(
                    "suggestionFormat '{sug_id}' has parentId {actual_parent:?}, expected {expected_parent:?}"
                )));
            }
            touched_ids.insert(sug_id.to_owned());
        } else {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "disallowed mark key '{key}' on pre-existing text"
            )));
        }
    }

    Ok(())
}

fn is_mark_inherited_at_boundary(
    base_chars: &[BTreeMap<String, LoroValue>],
    left_surviving_idx: Option<usize>,
    right_surviving_idx: Option<usize>,
    key: &str,
    val: &LoroValue,
) -> bool {
    let left_val = left_surviving_idx.and_then(|idx| base_chars.get(idx).and_then(|m| m.get(key)));
    let right_val =
        right_surviving_idx.and_then(|idx| base_chars.get(idx).and_then(|m| m.get(key)));

    // Marks with ExpandType::After (bold, italic, strike) inherit from the surviving character to the left.
    if EXPAND_AFTER_CONTENT_MARKS.contains(&key) && left_val == Some(val) {
        return true;
    }
    // Any mark strictly enclosing the insertion point (present identically on both surviving sides)
    // is inherited by Peritext.
    left_val == Some(val) && right_val == Some(val)
}

#[allow(clippy::too_many_arguments)]
fn validate_inserted_char_attrs(
    base_chars: &[BTreeMap<String, LoroValue>],
    left_surviving_idx: Option<usize>,
    right_surviving_idx: Option<usize>,
    deleted_span: Option<&Range<usize>>,
    base_pos: usize,
    owner_node_name: &str,
    block_parent: Option<&str>,
    shadow_attrs: &BTreeMap<String, LoroValue>,
    actor: &VerifiedActor,
    touched_ids: &mut BTreeSet<String>,
) -> Result<(), SuggestViolation> {
    let strict_parent = strictly_enclosing_other_author_insert_neighbors(
        base_chars,
        left_surviving_idx,
        right_surviving_idx,
        &actor.actor_key,
    )
    .or_else(|| block_parent.map(str::to_owned));

    let mut actor_insert_found: Option<(String, Option<String>)> = None;

    for (key, val) in shadow_attrs {
        if let Some(sug_id) = key.strip_prefix("suggestionInsert:") {
            let is_inherited = is_mark_inherited_at_boundary(
                base_chars,
                left_surviving_idx,
                right_surviving_idx,
                key,
                val,
            );
            if extract_str_field(val, "authorId") == Some(actor.actor_key.as_str()) {
                validate_suggestion_actor_meta(val, sug_id, actor, "suggestionInsert")?;
                let actual_parent =
                    extract_parent_id(val).map_err(SuggestViolation::InvalidNestedParent)?;
                if !is_inherited {
                    actor_insert_found = Some((sug_id.to_owned(), actual_parent));
                } else if actor_insert_found.is_none() {
                    // Typing strictly inside actor's own unaccepted suggestionInsert inherits it.
                    actor_insert_found = Some((sug_id.to_owned(), actual_parent));
                }
                touched_ids.insert(sug_id.to_owned());
            } else if is_inherited {
                // Strictly interior insertion naturally inherits the enclosing author's suggestionInsert.
                continue;
            } else {
                return Err(SuggestViolation::SpoofedAttribution(format!(
                    "inserted text carries non-inherited suggestionInsert '{sug_id}' owned by another author"
                )));
            }
        } else if let Some(sug_id) = key.strip_prefix("suggestionDelete:") {
            if is_mark_inherited_at_boundary(
                base_chars,
                left_surviving_idx,
                right_surviving_idx,
                key,
                val,
            ) {
                continue;
            }
            validate_suggestion_actor_meta(val, sug_id, actor, "suggestionDelete")?;
            touched_ids.insert(sug_id.to_owned());
        } else if let Some(rest) = key.strip_prefix("suggestionFormat:") {
            if owner_node_name == "codeBlock" {
                return Err(SuggestViolation::UnauthorizedMarkChange(
                    "suggestionFormat is not permitted inside codeBlock".to_owned(),
                ));
            }
            if is_mark_inherited_at_boundary(
                base_chars,
                left_surviving_idx,
                right_surviving_idx,
                key,
                val,
            ) {
                continue;
            }
            let Some((sug_id, target_mark)) = rest.split_once(':') else {
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "malformed suggestionFormat key '{key}'"
                )));
            };
            validate_suggestion_format_meta(val, sug_id, target_mark, actor)?;
            touched_ids.insert(sug_id.to_owned());
        } else if ALLOWED_CONTENT_MARKS.contains(&key.as_str()) {
            if !is_mark_inherited_at_boundary(
                base_chars,
                left_surviving_idx,
                right_surviving_idx,
                key,
                val,
            ) {
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "inserted text carries non-inherited content mark '{key}'"
                )));
            }
        } else {
            return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                "inserted text carries disallowed mark '{key}'"
            )));
        }
    }

    let Some((sug_id, actual_parent)) = actor_insert_found else {
        return Err(SuggestViolation::UnmarkedInsertion(format!(
            "inserted text at offset {base_pos} is missing suggestionInsert mark for actor '{}'",
            actor.actor_key
        )));
    };

    // Invariant 4: Nested parent linkage check for inserted text.
    if let Some(expected_parent) = strict_parent {
        if actual_parent.as_deref() != Some(expected_parent.as_str()) {
            return Err(SuggestViolation::InvalidNestedParent(format!(
                "inserted suggestionInsert '{sug_id}' strictly inside '{expected_parent}' has parentId {actual_parent:?}"
            )));
        }
    } else if let Some(ref claimed_parent) = actual_parent {
        // Outside strictly-interior nesting, parentId is valid only when supported by:
        // 1. A surviving neighbor (`left_surviving_idx` or `right_surviving_idx`) carrying an
        //    other-author `suggestionInsert:<claimed_parent>` (e.g., edge replacement), OR
        // 2. A surviving neighbor carrying actor's own `suggestionInsert:<sug_id>` with the same
        //    `parentId` (e.g., coalesced continuation of an edge replacement), OR
        // 3. An own-insertion inside the immediately deleted span (`deleted_span`) carrying
        //    `parentId == Some(claimed_parent)` (e.g., replacing across merged own spans).
        let parent_key = format!("suggestionInsert:{claimed_parent}");
        let own_key = format!("suggestionInsert:{sug_id}");
        let neighbor_matches = |idx: usize| -> bool {
            let Some(m) = base_chars.get(idx) else {
                return false;
            };
            if let Some(pv) = m.get(&parent_key) {
                if extract_str_field(pv, "authorId") != Some(actor.actor_key.as_str()) {
                    return true;
                }
            }
            if let Some(ov) = m.get(&own_key) {
                if extract_str_field(ov, "authorId") == Some(actor.actor_key.as_str())
                    && extract_parent_id(ov).ok().flatten().as_deref()
                        == Some(claimed_parent.as_str())
                {
                    return true;
                }
            }
            false
        };
        let deleted_own_matches = deleted_span.is_some_and(|span| {
            span.clone().any(|idx| {
                base_chars.get(idx).is_some_and(|m| {
                    own_deletable_insertion_info(m, &actor.actor_key)
                        .and_then(|(_, p)| p)
                        .as_deref()
                        == Some(claimed_parent.as_str())
                })
            })
        });
        let adjacent = left_surviving_idx.is_some_and(neighbor_matches)
            || right_surviving_idx.is_some_and(neighbor_matches)
            || deleted_own_matches;
        if !adjacent {
            return Err(SuggestViolation::InvalidNestedParent(format!(
                "suggestionInsert '{sug_id}' claims parentId '{claimed_parent}' without an enclosing or adjacent parent suggestion"
            )));
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_existing_list_diff(
    baseline_doc: &LoroDoc,
    shadow: &LoroDoc,
    cid: &ContainerID,
    owner_node_name: &str,
    insertion: Option<&InsertionScope>,
    items: &[ListDiffItem],
    actor: &VerifiedActor,
    touched_ids: &mut BTreeSet<String>,
    validated_new_containers: &mut HashSet<ContainerID>,
    deleted_baseline_containers: &mut HashSet<ContainerID>,
) -> Result<(), SuggestViolation> {
    let base_list = baseline_doc.get_list(cid.clone());
    let mut base_idx = 0usize;

    for item in items {
        match item {
            ListDiffItem::Retain { retain } => {
                base_idx += retain;
            }
            ListDiffItem::Delete { delete } => {
                for offset in 0..*delete {
                    let Some(removed) = base_list.get(base_idx + offset) else {
                        return Err(SuggestViolation::UnauthorizedDeletion(
                            "removed list element missing in baseline".to_owned(),
                        ));
                    };
                    match removed {
                        ValueOrContainer::Container(Container::Map(child_map)) => {
                            if !node_is_own_inserted_block(&child_map, &actor.actor_key)
                                || !subtree_is_deletable_by(&child_map, &actor.actor_key, 0)
                            {
                                return Err(SuggestViolation::UnauthorizedDeletion(format!(
                                    "Suggest actor '{}' attempted raw deletion of block '{}'",
                                    actor.actor_key,
                                    child_map.id()
                                )));
                            }
                            if let Some(ValueOrContainer::Container(Container::Map(attrs))) =
                                child_map.get(ATTRIBUTES_KEY)
                            {
                                if let Some(ValueOrContainer::Value(sb)) =
                                    attrs.get("suggestionBlock")
                                {
                                    if let Some(id) = extract_str_field(&sb, "id") {
                                        touched_ids.insert(id.to_owned());
                                    }
                                }
                            }
                            collect_subtree_ids(&child_map, deleted_baseline_containers, 0);
                        }
                        ValueOrContainer::Container(Container::Text(child_text)) => {
                            let chars = char_attrs_snapshot(&child_text);
                            for c in &chars {
                                let Some((own_id, _)) =
                                    own_deletable_insertion_info(c, &actor.actor_key)
                                else {
                                    return Err(SuggestViolation::UnauthorizedDeletion(format!(
                                        "Suggest actor '{}' attempted raw deletion of LoroText container '{}'",
                                        actor.actor_key,
                                        child_text.id()
                                    )));
                                };
                                touched_ids.insert(own_id);
                            }
                            deleted_baseline_containers.insert(child_text.id());
                        }
                        _ => {
                            return Err(SuggestViolation::UnauthorizedDeletion(
                                "unauthorized removal of non-container list item".to_owned(),
                            ));
                        }
                    }
                }
                base_idx += delete;
            }
            ListDiffItem::Insert { insert, is_move } => {
                if has_pending_source(baseline_doc, cid) || has_pending_source(shadow, cid) {
                    return Err(pending_source_violation());
                }
                if *is_move {
                    return Err(SuggestViolation::UnauthorizedBlockMutation(
                        "Suggest role cannot move blocks".to_owned(),
                    ));
                }
                for inserted in insert {
                    match inserted {
                        ValueOrContainer::Container(Container::Map(new_map)) => {
                            if insertion.is_some() && !is_textblock_node_name(owner_node_name) {
                                return Err(SuggestViolation::UnauthorizedBlockMutation(
                                    "cannot insert structural blocks inside an open block insertion".to_owned(),
                                ));
                            }
                            let shadow_map = shadow.get_map(new_map.id());
                            validate_newly_inserted_block_tree(
                                &shadow_map,
                                actor,
                                None,
                                insertion
                                    .and_then(|scope| scope.other_author_parent(actor))
                                    .as_deref(),
                                touched_ids,
                                validated_new_containers,
                                0,
                            )?;
                        }
                        ValueOrContainer::Container(Container::Text(new_text)) => {
                            let shadow_text = shadow.get_text(new_text.id());
                            validate_newly_inserted_text(
                                &shadow_text,
                                owner_node_name,
                                actor,
                                insertion
                                    .and_then(|scope| scope.other_author_parent(actor))
                                    .as_deref(),
                                None,
                                touched_ids,
                            )?;
                            validated_new_containers.insert(shadow_text.id());
                        }
                        _ => {
                            return Err(SuggestViolation::UnauthorizedBlockMutation(
                                "Suggest role inserted unexpected non-container element in children list".to_owned(),
                            ));
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn collect_subtree_ids(node_map: &LoroMap, out: &mut HashSet<ContainerID>, depth: usize) {
    if depth > MAX_SCHEMA_DEPTH {
        return;
    }
    out.insert(node_map.id());
    if let Some(ValueOrContainer::Container(Container::Map(attrs))) = node_map.get(ATTRIBUTES_KEY) {
        out.insert(attrs.id());
    }
    if let Some(ValueOrContainer::Container(Container::List(children))) = node_map.get(CHILDREN_KEY)
    {
        out.insert(children.id());
        for idx in 0..children.len() {
            match children.get(idx) {
                Some(ValueOrContainer::Container(Container::Text(t))) => {
                    out.insert(t.id());
                }
                Some(ValueOrContainer::Container(Container::Map(m))) => {
                    collect_subtree_ids(&m, out, depth + 1);
                }
                _ => {}
            }
        }
    }
}

fn validate_newly_inserted_block_tree(
    node_map: &LoroMap,
    actor: &VerifiedActor,
    inherited_block_id: Option<&str>,
    expected_parent: Option<&str>,
    touched_ids: &mut BTreeSet<String>,
    validated_new_containers: &mut HashSet<ContainerID>,
    depth: usize,
) -> Result<(), SuggestViolation> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SuggestViolation::Schema(
            crate::SchemaError::ExceedsMaxDepth {
                max_depth: MAX_SCHEMA_DEPTH,
            },
        ));
    }

    validated_new_containers.insert(node_map.id());
    let node_name = read_node_name(node_map)?;
    let allowed_new_ops: &[&str] = if is_textblock_node_name(&node_name) {
        &["insert", "split"]
    } else {
        &["insert"]
    };

    let mut own_block_id = None;
    if let Some(ValueOrContainer::Container(Container::Map(attrs))) = node_map.get(ATTRIBUTES_KEY) {
        validated_new_containers.insert(attrs.id());
        if let Some(ValueOrContainer::Value(val)) = attrs.get("suggestionBlock") {
            if is_active_mark_value(&val) {
                let id =
                    validate_suggestion_block_meta(&val, actor, allowed_new_ops, expected_parent)?;
                if inherited_block_id.is_some_and(|parent| id != parent) {
                    return Err(SuggestViolation::InvalidNestedParent(
                        "a newly inserted subtree must share its structural suggestion id"
                            .to_owned(),
                    ));
                }
                touched_ids.insert(id.clone());
                own_block_id = Some(id);
            }
        }
    }

    let block_id = inherited_block_id.or(own_block_id.as_deref());
    if block_id.is_none()
        || (matches!(
            node_name.as_str(),
            "image" | "hardBreak" | "footnoteReference"
        ) && own_block_id.is_none())
    {
        return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
            "newly inserted block '{}' must carry valid suggestionBlock ({allowed_new_ops:?}) for actor '{}'",
            node_map.id(),
            actor.actor_key
        )));
    }

    if let Some(ValueOrContainer::Container(Container::List(children))) = node_map.get(CHILDREN_KEY)
    {
        validated_new_containers.insert(children.id());
        for idx in 0..children.len() {
            match children.get(idx) {
                Some(ValueOrContainer::Container(Container::Text(text))) => {
                    validate_newly_inserted_text(
                        &text,
                        &node_name,
                        actor,
                        None,
                        block_id,
                        touched_ids,
                    )?;
                    validated_new_containers.insert(text.id());
                }
                Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                    validate_newly_inserted_block_tree(
                        &child_map,
                        actor,
                        block_id,
                        None,
                        touched_ids,
                        validated_new_containers,
                        depth + 1,
                    )?;
                }
                _ => {
                    return Err(SuggestViolation::UnauthorizedBlockMutation(
                        "newly inserted block contains invalid child element".to_owned(),
                    ));
                }
            }
        }
    }

    Ok(())
}

fn validate_newly_inserted_text(
    text: &LoroText,
    owner_node_name: &str,
    actor: &VerifiedActor,
    expected_parent: Option<&str>,
    block_id: Option<&str>,
    touched_ids: &mut BTreeSet<String>,
) -> Result<(), SuggestViolation> {
    let chars = char_attrs_snapshot(text);
    for (idx, attrs) in chars.iter().enumerate() {
        let mut has_own_insert = false;
        for (key, val) in attrs {
            if key.starts_with("suggestion") {
                let actual_parent =
                    extract_parent_id(val).map_err(SuggestViolation::InvalidNestedParent)?;
                if actual_parent.as_deref() != expected_parent {
                    return Err(SuggestViolation::InvalidNestedParent(format!(
                        "new text claims parentId {actual_parent:?}, expected {expected_parent:?}"
                    )));
                }
            }
            if let Some(sug_id) = key.strip_prefix("suggestionInsert:") {
                validate_suggestion_actor_meta(val, sug_id, actor, "suggestionInsert")?;
                has_own_insert |= block_id.is_none_or(|id| id == sug_id);
                touched_ids.insert(sug_id.to_owned());
            } else if let Some(sug_id) = key.strip_prefix("suggestionDelete:") {
                validate_suggestion_actor_meta(val, sug_id, actor, "suggestionDelete")?;
                touched_ids.insert(sug_id.to_owned());
            } else if let Some(rest) = key.strip_prefix("suggestionFormat:") {
                if owner_node_name == "codeBlock" {
                    return Err(SuggestViolation::UnauthorizedMarkChange(
                        "suggestionFormat is not permitted inside codeBlock".to_owned(),
                    ));
                }
                let Some((sug_id, target_mark)) = rest.split_once(':') else {
                    return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                        "malformed suggestionFormat key '{key}'"
                    )));
                };
                validate_suggestion_format_meta(val, sug_id, target_mark, actor)?;
                touched_ids.insert(sug_id.to_owned());
            } else if !(block_id.is_some() && ALLOWED_CONTENT_MARKS.contains(&key.as_str())) {
                return Err(SuggestViolation::UnauthorizedMarkChange(format!(
                    "newly inserted text carries disallowed mark '{key}'"
                )));
            }
        }
        if !has_own_insert {
            return Err(SuggestViolation::UnmarkedInsertion(format!(
                "newly inserted text at offset {idx} in '{}' is missing suggestionInsert for actor '{}'",
                text.id(),
                actor.actor_key
            )));
        }
    }
    Ok(())
}

pub(crate) const PENDING_BLOCK: &str =
    "This block contains another suggestion. Review it before changing the block.";

fn pending_source_violation() -> SuggestViolation {
    SuggestViolation::UnauthorizedBlockMutation(
        "cannot suggest an edit inside a pending structural suggestion source".to_owned(),
    )
}

struct StructuralValidation<'a> {
    shadow: &'a LoroDoc,
    baseline_reachable: &'a HashMap<ContainerID, ContainerRole>,
    groups: HashMap<ContainerID, BTreeMap<usize, BlockReplacement>>,
}

impl StructuralValidation<'_> {
    fn verify_source(
        &mut self,
        source: &LoroMap,
        meta: &LoroValue,
    ) -> Result<(), SuggestViolation> {
        let invalid = |message: &str| SuggestViolation::UnauthorizedBlockMutation(message.into());
        let op = block_op(meta).ok_or_else(|| invalid("invalid structural operation"))?;
        if op.is_insertion() {
            return Ok(());
        }
        let path = self
            .shadow
            .get_path_to_container(&source.id())
            .ok_or_else(|| invalid("structural source is unreachable"))?;
        let [.., (list_id, _), (_, loro::Index::Seq(i))] = path.as_slice() else {
            return Err(invalid("structural source must be in a sibling list"));
        };
        if has_pending_source(self.shadow, list_id) {
            return Err(pending_source_violation());
        }
        let list = self.shadow.get_list(list_id.clone());
        let replacement = self
            .groups
            .entry(list_id.clone())
            .or_insert_with(|| block_groups(&list).sources)
            .get(i);
        if matches!(op, BlockOp::Attr | BlockOp::Join)
            && replacement.is_none_or(|replacement| {
                self.baseline_reachable.contains_key(&replacement.node_id)
            })
        {
            return Err(invalid(
                "structural source needs a contiguous replacement in the same update",
            ));
        }
        if op == BlockOp::Join {
            let is_textblock = |node: &LoroMap| {
                matches!(read_node_name(node).as_deref(), Ok("paragraph" | "heading"))
            };
            let previous = i.checked_sub(1).and_then(|i| list.get(i));
            if !is_textblock(source)
                || !matches!(previous,
                Some(ValueOrContainer::Container(Container::Map(node)))
                    if is_textblock(&node) && self.baseline_reachable.contains_key(&node.id()))
            {
                return Err(invalid("join needs a preceding compatible text block"));
            }
        }
        let group = extract_str_field(meta, "sourceGroup");
        if (group.is_some() || matches!(op, BlockOp::Attr | BlockOp::Join))
            && (group.is_none()
                || group != replacement.map(|replacement| replacement.source_group.as_str()))
        {
            return Err(invalid(
                "structural source range does not match the staged replacement",
            ));
        }
        if has_pending_descendants(source) {
            return Err(invalid(PENDING_BLOCK));
        }
        let expected = block_source_digest(source).map_err(|error| invalid(&error.to_string()))?;
        if extract_str_field(meta, "sourceDigest") != Some(&expected) {
            return Err(invalid(
                "structural source snapshot does not match the committed block",
            ));
        }
        Ok(())
    }
}

fn verify_attr_baseline(
    node: &LoroMap,
    attrs: &LoroMap,
    metadata: &LoroValue,
) -> Result<(), SuggestViolation> {
    let (previous_type, previous_attrs) = previous_block_state(metadata);
    let name = read_node_name(node)?;
    let LoroValue::Map(current) = attrs.get_deep_value() else {
        unreachable!("attributes are a map")
    };
    if previous_type.is_some_and(|previous| previous != name)
        || previous_attrs.is_some_and(|previous| {
            current
                .iter()
                .filter(|(key, value)| {
                    key.as_str() != SUGGESTION_BLOCK_KEY && !matches!(value, LoroValue::Null)
                })
                .count()
                != previous.len()
                || previous
                    .iter()
                    .any(|(key, value)| current.get(key) != Some(value))
        })
    {
        return Err(SuggestViolation::UnauthorizedBlockMutation(
            "block conversion rollback state differs from the committed block".to_owned(),
        ));
    }
    Ok(())
}

fn validate_existing_attrs_diff(
    baseline_doc: &LoroDoc,
    attrs_cid: &ContainerID,
    owner_node_id: &ContainerID,
    structural: &mut StructuralValidation<'_>,
    updated: &[(String, Option<ValueOrContainer>)],
    actor: &VerifiedActor,
    touched_ids: &mut BTreeSet<String>,
) -> Result<(), SuggestViolation> {
    let base_owner = baseline_doc.get_map(owner_node_id.clone());
    let base_attrs = baseline_doc.get_map(attrs_cid.clone());
    let own_inserted_block = node_is_own_inserted_block(&base_owner, &actor.actor_key);

    for (key, new_val_opt) in updated {
        if key == "suggestionBlock" {
            let old_sb = match base_attrs.get("suggestionBlock") {
                Some(ValueOrContainer::Value(v)) if is_active_mark_value(&v) => Some(v),
                _ => None,
            };

            let new_active = match new_val_opt {
                None => None,
                Some(ValueOrContainer::Value(v)) if !is_active_mark_value(v) => None,
                Some(ValueOrContainer::Value(v)) => Some(v),
                Some(_) => {
                    return Err(SuggestViolation::UnauthorizedBlockMutation(
                        "suggestionBlock must be a value map".to_owned(),
                    ));
                }
            };

            match new_active {
                None => {
                    // Clearing suggestionBlock: only permitted for actor's own non-insert/non-split
                    // block suggestion (clearing op == "insert" or "split" without deleting the
                    // block would self-accept it!).
                    let Some(old_val) = old_sb else {
                        continue;
                    };
                    if !owned_mark(&old_val, &actor.actor_key) {
                        return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                            "Suggest actor '{}' cannot remove another author's suggestionBlock",
                            actor.actor_key
                        )));
                    }
                    if let Some(old_op @ ("insert" | "split")) = extract_str_field(&old_val, "op") {
                        return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                            "Suggest role cannot clear suggestionBlock.op == '{old_op}' without deleting the block"
                        )));
                    }
                    if let Some(id) = extract_str_field(&old_val, "id") {
                        touched_ids.insert(id.to_owned());
                    }
                }
                Some(new_val) => {
                    if let Some(ref old_val) = old_sb {
                        if extract_str_field(old_val, "authorId") != Some(actor.actor_key.as_str())
                        {
                            return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                                "Suggest actor '{}' cannot overwrite another author's suggestionBlock",
                                actor.actor_key
                            )));
                        }
                    }
                    let old_op = old_sb.as_ref().and_then(|v| extract_str_field(v, "op"));
                    let allowed_ops: &[&str] = match old_op {
                        // Lock op strictly on inserted/split blocks so op cannot be downgraded to
                        // "attr" and cleared in a 2-step self-accept bypass.
                        Some("insert") => &["insert"],
                        Some("split") => &["split"],
                        _ => {
                            // Never allow retroactively stamping op == "insert" or "split" onto a
                            // pre-existing baseline block!
                            &["delete", "attr", "join"]
                        }
                    };
                    let parent = old_sb
                        .as_ref()
                        .map(extract_parent_id)
                        .transpose()
                        .map_err(SuggestViolation::InvalidNestedParent)?
                        .flatten();
                    let id = validate_suggestion_block_meta(
                        new_val,
                        actor,
                        allowed_ops,
                        parent.as_deref(),
                    )?;
                    if block_op(new_val) == Some(BlockOp::Attr) {
                        verify_attr_baseline(&base_owner, &base_attrs, new_val)?;
                    }
                    structural.verify_source(&base_owner, new_val)?;
                    touched_ids.insert(id);
                }
            }
        } else if !own_inserted_block || !subtree_is_deletable_by(&base_owner, &actor.actor_key, 0)
        {
            return Err(SuggestViolation::UnauthorizedBlockMutation(format!(
                "Suggest role cannot mutate block attribute '{key}' directly"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{
        export_prosemirror_json, import_prosemirror_json, init_empty_doc, summarize_doc, Role,
        ViewProjection, NODE_NAME_KEY,
    };
    use loro::LoroList;
    use serde_json::json;

    fn alice_edit() -> VerifiedActor {
        VerifiedActor {
            actor_key: "user:alice".to_owned(),
            display_name: "Alice".to_owned(),
            role: Role::Edit,
        }
    }

    fn bob_suggest() -> VerifiedActor {
        VerifiedActor {
            actor_key: "user:bob".to_owned(),
            display_name: "Bob".to_owned(),
            role: Role::Suggest,
        }
    }

    fn carol_suggest() -> VerifiedActor {
        VerifiedActor {
            actor_key: "user:carol".to_owned(),
            display_name: "Carol".to_owned(),
            role: Role::Suggest,
        }
    }

    fn viewer_actor() -> VerifiedActor {
        VerifiedActor {
            actor_key: "user:viewer".to_owned(),
            display_name: "Viewer".to_owned(),
            role: Role::View,
        }
    }

    fn setup_doc_with_text(initial: &str) -> (LoroDoc, ContainerID) {
        let doc = LoroDoc::new();
        init_empty_doc(&doc).unwrap();
        let text = first_paragraph_text(&doc);
        if !initial.is_empty() {
            text.insert(0, initial).unwrap();
            doc.commit();
        }
        let cid = text.id();
        (doc, cid)
    }

    fn first_paragraph_text(doc: &LoroDoc) -> LoroText {
        let root = doc.get_map(ROOT_DOC_KEY);
        let Some(ValueOrContainer::Container(Container::List(children))) = root.get(CHILDREN_KEY)
        else {
            panic!("missing doc.children");
        };
        let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
            panic!("missing first paragraph");
        };
        let Some(ValueOrContainer::Container(Container::List(p_children))) = para.get(CHILDREN_KEY)
        else {
            panic!("missing paragraph.children");
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
            panic!("missing first LoroText");
        };
        text
    }

    fn fork_peer(server_doc: &LoroDoc) -> LoroDoc {
        let peer = server_doc.fork();
        configure_loro_styles(&peer);
        peer
    }

    #[test]
    fn valid_suggest_insert_delete_replace_coalesce_own_backspace_format_and_withdraw() {
        let (server_doc, cid) = setup_doc_with_text("We use Postgres 14 for all primary nodes.");
        let mut shadow: Option<LoroDoc> = None;
        let bob = bob_suggest();
        let bob_doc = fork_peer(&server_doc);

        // 1. Insert with 5s coalescing: " really" then " fast" within 5000ms.
        let r1 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            40..40,
            " really",
            &bob,
            "sug_ins_1",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        assert_eq!(r1.sug_id, "sug_ins_1");
        assert!(r1.created_new);
        let v1 =
            validate_suggest_update(&server_doc, &mut shadow, &r1.update_bytes, &bob, 1_000_000)
                .expect("valid insert");
        assert!(v1.touched_suggestion_ids.contains(&"sug_ins_1".to_owned()));
        server_doc.import(&r1.update_bytes).unwrap();

        let r2 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            47..47,
            " fast",
            &bob,
            "sug_ins_2",
            &SuggestCoalesceContext::with_active(&r1.sug_id, 1_000, 3_500),
        )
        .unwrap();
        assert_eq!(
            r2.sug_id, "sug_ins_1",
            "contiguous typing within 5s must coalesce"
        );
        assert!(!r2.created_new);
        validate_suggest_update(&server_doc, &mut shadow, &r2.update_bytes, &bob, 1_000_000)
            .expect("valid coalesced insert");
        server_doc.import(&r2.update_bytes).unwrap();

        // After 5s window expires, contiguous typing starts a new suggestion id.
        let r3 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            52..52,
            "!",
            &bob,
            "sug_ins_3",
            &SuggestCoalesceContext::with_active(&r2.sug_id, 3_500, 9_000),
        )
        .unwrap();
        assert_eq!(r3.sug_id, "sug_ins_3");
        assert!(r3.created_new);
        validate_suggest_update(&server_doc, &mut shadow, &r3.update_bytes, &bob, 1_000_000)
            .expect("valid post-window insert");
        server_doc.import(&r3.update_bytes).unwrap();

        // 2. Backspace own insertion in place (no nested suggestionDelete!) and vanish on full delete.
        let r4 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            52..53,
            "",
            &bob,
            "sug_unused",
            &SuggestCoalesceContext::fresh(9_500),
        )
        .unwrap();
        assert_eq!(r4.sug_id, "sug_ins_3");
        assert!(r4.removed_empty_suggestion);
        validate_suggest_update(&server_doc, &mut shadow, &r4.update_bytes, &bob, 1_000_000)
            .expect("valid own insertion backspace");
        server_doc.import(&r4.update_bytes).unwrap();
        assert!(!first_paragraph_text(&server_doc).to_string().ends_with('!'));

        // 3. Atomic replacement of baseline "14" -> "16" sharing one sug_id.
        let r5 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            16..18,
            "16",
            &bob,
            "sug_rep_1",
            &SuggestCoalesceContext::fresh(10_000),
        )
        .unwrap();
        assert_eq!(r5.sug_id, "sug_rep_1");
        assert!(r5.created_new);
        validate_suggest_update(&server_doc, &mut shadow, &r5.update_bytes, &bob, 1_000_000)
            .expect("valid atomic replacement");
        server_doc.import(&r5.update_bytes).unwrap();
        assert!(first_paragraph_text(&server_doc)
            .to_string()
            .contains("Postgres 1416"));

        // 4. Delete baseline "primary " -> stays inline with suggestionDelete.
        let cur_str = first_paragraph_text(&bob_doc).to_string();
        let prim_start = cur_str.find("primary ").unwrap();
        let r6 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            prim_start..(prim_start + 8),
            "",
            &bob,
            "sug_del_1",
            &SuggestCoalesceContext::fresh(11_000),
        )
        .unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &r6.update_bytes, &bob, 1_000_000)
            .expect("valid baseline delete suggestion");
        server_doc.import(&r6.update_bytes).unwrap();
        assert!(first_paragraph_text(&server_doc)
            .to_string()
            .contains("primary "));

        // 5. Format suggestion: bold "Postgres".
        let r7 = build_suggest_format_edit(
            &bob_doc,
            &cid,
            7..15,
            "bold",
            None,
            FormatOp::Add,
            &bob,
            "sug_fmt_1",
            12_000,
        )
        .unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &r7.update_bytes, &bob, 1_000_000)
            .expect("valid format suggestion");
        server_doc.import(&r7.update_bytes).unwrap();

        let summary = summarize_doc(&server_doc).unwrap();
        assert_eq!(summary.open_suggestion_count, 4);

        // 6. Self-withdraw sug_rep_1 (deletes "16" and unmarks suggestionDelete on "14").
        let w_bytes = withdraw_own_suggestion(&bob_doc, "sug_rep_1", &bob).unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &w_bytes, &bob, 1_000_000)
            .expect("valid self-withdraw");
        server_doc.import(&w_bytes).unwrap();
        assert!(first_paragraph_text(&server_doc)
            .to_string()
            .contains("Postgres 14 for"));
        assert!(!first_paragraph_text(&server_doc)
            .to_string()
            .contains("1416"));

        // Clean baseline projection still equals original baseline text.
        let baseline_pm: JsonValue = serde_json::from_slice(
            &export_prosemirror_json(&server_doc, ViewProjection::AcceptedBaseline).unwrap(),
        )
        .unwrap();
        let p_runs = baseline_pm["content"][0]["content"].as_array().unwrap();
        let joined: String = p_runs.iter().filter_map(|r| r["text"].as_str()).collect();
        assert_eq!(joined, "We use Postgres 14 for all primary nodes.");
    }

    #[test]
    fn nested_suggestions_edge_and_strictly_interior_match_loro_peritext() {
        let (server_doc, cid) = setup_doc_with_text("Plan: ");
        let alice = alice_edit();
        let bob = bob_suggest();
        let carol = carol_suggest();

        // Alice (in Suggesting mode) inserts "ship on Tuesday morning" as sug_a1.
        let alice_doc = fork_peer(&server_doc);
        let a_res = build_suggest_text_edit(
            &alice_doc,
            &cid,
            6..6,
            "ship on Tuesday morning",
            &alice,
            "sug_a1",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        server_doc.import(&a_res.update_bytes).unwrap();
        let mut shadow: Option<LoroDoc> = None;

        // Bob replaces strictly interior "Tuesday" (14..21) with "Thursday".
        // Right edge 21 is strictly inside Alice's 6..29 span, so Peritext inherits sug_a1 on "Thursday"!
        let bob_doc = fork_peer(&server_doc);
        let b_int = build_suggest_text_edit(
            &bob_doc,
            &cid,
            14..21,
            "Thursday",
            &bob,
            "sug_b_int",
            &SuggestCoalesceContext::fresh(2_000),
        )
        .unwrap();
        assert_eq!(b_int.parent_id.as_deref(), Some("sug_a1"));
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &b_int.update_bytes,
            &bob,
            1_000_000,
        )
        .expect("strictly interior nested replacement must validate");
        server_doc.import(&b_int.update_bytes).unwrap();

        // Verify empirically that Peritext inherited suggestionInsert:sug_a1 on "Thursday" AND Bob's mark is present.
        let chars_after_int = char_attrs_snapshot(&first_paragraph_text(&server_doc));
        assert!(chars_after_int[21].contains_key("suggestionInsert:sug_a1"));
        assert!(chars_after_int[21].contains_key("suggestionInsert:sug_b_int"));

        // Bob backspaces "day" (last 3 chars of his own strictly-interior "Thursday") in place!
        let b_bs = build_suggest_text_edit(
            &bob_doc,
            &cid,
            26..29,
            "",
            &bob,
            "sug_unused",
            &SuggestCoalesceContext::fresh(2_500),
        )
        .unwrap();
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &b_bs.update_bytes,
            &bob,
            1_000_000,
        )
        .expect("backspacing own nested insertion inside parent must validate");
        server_doc.import(&b_bs.update_bytes).unwrap();

        // Carol replaces the trailing edge word "morning" with "evening" (at right edge of sug_a1).
        let carol_doc = fork_peer(&server_doc);
        let cur = first_paragraph_text(&carol_doc).to_string();
        let m_start = cur.find("morning").unwrap();
        let c_edge = build_suggest_text_edit(
            &carol_doc,
            &cid,
            m_start..(m_start + 7),
            "evening",
            &carol,
            "sug_c_edge",
            &SuggestCoalesceContext::fresh(3_000),
        )
        .unwrap();
        assert_eq!(c_edge.parent_id.as_deref(), Some("sug_a1"));
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &c_edge.update_bytes,
            &carol,
            1_000_000,
        )
        .expect("edge nested replacement must validate");
        server_doc.import(&c_edge.update_bytes).unwrap();

        // At right edge of sug_a1, ExpandType::None prevents "evening" from inheriting sug_a1,
        // while "evening" still carries parentId = "sug_a1".
        let chars_after_edge = char_attrs_snapshot(&first_paragraph_text(&server_doc));
        let last_char = chars_after_edge.last().unwrap();
        assert!(!last_char.contains_key("suggestionInsert:sug_a1"));
        let c_meta = last_char.get("suggestionInsert:sug_c_edge").unwrap();
        assert_eq!(
            extract_parent_id(c_meta).unwrap().as_deref(),
            Some("sug_a1")
        );

        // Carol continues typing "!" within 5s coalescing onto her edge replacement.
        let end_len = first_paragraph_text(&carol_doc).len_unicode();
        let c_cont = build_suggest_text_edit(
            &carol_doc,
            &cid,
            end_len..end_len,
            "!",
            &carol,
            "sug_c_edge_2",
            &SuggestCoalesceContext::with_active("sug_c_edge", 3_000, 4_000),
        )
        .unwrap();
        assert_eq!(c_cont.sug_id, "sug_c_edge");
        assert_eq!(c_cont.parent_id.as_deref(), Some("sug_a1"));
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &c_cont.update_bytes,
            &carol,
            1_000_000,
        )
        .expect("coalesced continuation of edge replacement must validate");
        server_doc.import(&c_cont.update_bytes).unwrap();
    }

    #[test]
    fn utf16_emoji_and_multibyte_offsets_remain_exact() {
        let initial = "Hi 🚀 café 世界";
        let (server_doc, cid) = setup_doc_with_text(initial);
        let mut shadow: Option<LoroDoc> = None;
        let bob = bob_suggest();
        let bob_doc = fork_peer(&server_doc);

        // UTF-16 offsets: "Hi " (3) + "🚀" (2 UTF-16 units) + " " (1) = 6 -> "café" is 6..10 in UTF-16.
        let cafe_utf16_start = initial.encode_utf16().count() - "café 世界".encode_utf16().count();
        let cafe_utf16_end = cafe_utf16_start + "café".encode_utf16().count();
        assert_eq!(cafe_utf16_start, 6);
        assert_eq!(cafe_utf16_end, 10);

        // Surrogate-splitting offset (4 is mid-🚀) must be rejected cleanly.
        assert!(utf16_offset_to_unicode(initial, 4).is_err());

        let res = build_suggest_text_edit_utf16(
            &bob_doc,
            &cid,
            cafe_utf16_start..cafe_utf16_end,
            "tea 🍵",
            &bob,
            "sug_emoji",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &res.update_bytes, &bob, 1_000_000)
            .expect("emoji UTF-16 suggest replace must validate");
        server_doc.import(&res.update_bytes).unwrap();
        assert_eq!(
            first_paragraph_text(&server_doc).to_string(),
            "Hi 🚀 cafétea 🍵 世界"
        );

        // Format suggestion on "🚀" (UTF-16 range 3..5 -> Unicode range 3..4).
        let fmt = build_suggest_format_edit_utf16(
            &bob_doc,
            &cid,
            3..5,
            "italic",
            None,
            FormatOp::Add,
            &bob,
            "sug_emoji_fmt",
            2_000,
        )
        .unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &fmt.update_bytes, &bob, 1_000_000)
            .expect("emoji format suggestion must validate");
    }

    #[test]
    fn validator_rejects_all_forged_suggest_attacks_and_clears_shadow() {
        let (server_doc, cid) = setup_doc_with_text("Baseline prose with ");
        let alice = alice_edit();
        let bob = bob_suggest();

        // Add an existing suggestion by Alice so Bob can attempt forged Accept/Reject & missing parentId.
        let alice_doc = fork_peer(&server_doc);
        let a_ins = build_suggest_text_edit(
            &alice_doc,
            &cid,
            20..20,
            "Alice proposal",
            &alice,
            "sug_alice",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        server_doc.import(&a_ins.update_bytes).unwrap();
        let baseline_pm_before =
            export_prosemirror_json(&server_doc, ViewProjection::Full).unwrap();

        let mut shadow: Option<LoroDoc> = Some(fork_peer(&server_doc));

        // Attack 1: Permission denied for View role.
        let err =
            validate_suggest_update(&server_doc, &mut shadow, &[], &viewer_actor(), 1_000_000)
                .unwrap_err();
        assert!(matches!(err, SuggestViolation::PermissionDenied(_)));
        assert!(shadow.is_none());

        // Attack 2: Malformed binary update.
        shadow = Some(fork_peer(&server_doc));
        let err = validate_suggest_update(
            &server_doc,
            &mut shadow,
            &[0xff, 0x00, 0x01, 0x02],
            &bob,
            1_000_000,
        )
        .unwrap_err();
        assert!(matches!(err, SuggestViolation::MalformedUpdate(_)));
        assert!(shadow.is_none());

        // Attack 3: Raw deletion of baseline text.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue.get_text(cid.clone()).delete(0, 8).unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedDeletion(_)));
            assert!(shadow.is_none());
        }

        // Attack 4: Raw deletion of Alice's suggestionInsert.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue.get_text(cid.clone()).delete(20, 5).unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedDeletion(_)));
            assert!(shadow.is_none());
        }

        // Attack 5: Unmarked insertion into existing LoroText.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue.get_text(cid.clone()).insert(0, "sneaky ").unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnmarkedInsertion(_)));
            assert!(shadow.is_none());
        }

        // Attack 6: Unmarked text inside a newly inserted block (even with valid suggestionBlock).
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let root = rogue.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(children)) =
                root.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let new_para = children.push_container(LoroMap::new()).unwrap();
            new_para.insert(NODE_NAME_KEY, "paragraph").unwrap();
            let attrs = new_para
                .insert_container(ATTRIBUTES_KEY, LoroMap::new())
                .unwrap();
            attrs
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_blk",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 1000,
                        "op": "insert"
                    })),
                )
                .unwrap();
            let p_children = new_para
                .insert_container(CHILDREN_KEY, LoroList::new())
                .unwrap();
            let new_text = p_children.push_container(LoroText::new()).unwrap();
            new_text.insert(0, "unmarked stealth text").unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnmarkedInsertion(_)));
            assert!(shadow.is_none());
        }

        // Attack 7: Spoofed authorId on suggestionInsert.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let text = rogue.get_text(cid.clone());
            text.insert(0, "forged ").unwrap();
            text.mark(
                0..7,
                "suggestionInsert:sug_spoof",
                make_suggestion_meta("sug_spoof", &alice, 2_000, None),
            )
            .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::SpoofedAttribution(_)));
            assert!(shadow.is_none());
        }

        // Attack 8: Retroactive suggestionInsert on baseline text (2-step wrap-then-delete bypass).
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_text(cid.clone())
                .mark(
                    0..8,
                    "suggestionInsert:sug_wrap",
                    make_suggestion_meta("sug_wrap", &bob, 2_000, None),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
            assert!(shadow.is_none());
        }

        // Attack 9: Unauthorized unmark of Alice's suggestionInsert (forged Accept).
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_text(cid.clone())
                .unmark(20..34, "suggestionInsert:sug_alice")
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
            assert!(shadow.is_none());
        }

        // Attack 10: Direct committed content mark mutation (`bold`).
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_text(cid.clone())
                .mark(0..8, "bold", LoroValue::Map(Default::default()))
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
            assert!(shadow.is_none());
        }

        // Attack 11: Missing parentId on nested suggestionDelete inside Alice's suggestionInsert.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_text(cid.clone())
                .mark(
                    20..25,
                    "suggestionDelete:sug_noparent",
                    make_suggestion_meta("sug_noparent", &bob, 2_000, None),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(err, SuggestViolation::InvalidNestedParent(_)));
            assert!(shadow.is_none());
        }

        // Attack 12: Direct block attribute / nodeName mutation.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let root = rogue.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(children)) =
                root.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let ValueOrContainer::Container(Container::Map(para)) = children.get(0).unwrap() else {
                panic!("missing para");
            };
            para.insert(NODE_NAME_KEY, "heading").unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Attack 13: Mutation targeting unreachable container outside root "doc".
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let hidden = rogue.get_text("secret_side_channel");
            hidden.insert(0, "smuggled").unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Attack 14: Self-accept bypass (unmarking own suggestionInsert without deleting chars).
        {
            let bob_doc = fork_peer(&server_doc);
            let b_ins = build_suggest_text_edit(
                &bob_doc,
                &cid,
                0..0,
                "own ",
                &bob,
                "sug_bob_self",
                &SuggestCoalesceContext::fresh(3_000),
            )
            .unwrap();
            let temp_server = fork_peer(&server_doc);
            temp_server.import(&b_ins.update_bytes).unwrap();
            let mut temp_shadow = None;

            let vv = bob_doc.oplog_vv();
            bob_doc
                .get_text(cid.clone())
                .unmark(0..4, "suggestionInsert:sug_bob_self")
                .unwrap();
            bob_doc.commit();
            let self_accept_bytes = bob_doc.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(
                &temp_server,
                &mut temp_shadow,
                &self_accept_bytes,
                &bob,
                1_000_000,
            )
            .unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
            assert!(temp_shadow.is_none());
        }

        // Attack 15: DocTooLarge enforcement.
        {
            let bob_doc = fork_peer(&server_doc);
            let ins = build_suggest_text_edit(
                &bob_doc,
                &cid,
                0..0,
                "abc",
                &bob,
                "sug_small",
                &SuggestCoalesceContext::fresh(4_000),
            )
            .unwrap();
            let err =
                validate_suggest_update(&server_doc, &mut shadow, &ins.update_bytes, &bob, 16)
                    .unwrap_err();
            assert!(matches!(err, SuggestViolation::DocTooLarge { .. }));
            assert!(shadow.is_none());
        }

        // Verify server_doc remained completely untouched across all attacks.
        let baseline_pm_after = export_prosemirror_json(&server_doc, ViewProjection::Full).unwrap();
        assert_eq!(baseline_pm_before, baseline_pm_after);
    }

    #[test]
    fn suggest_insert_adjacent_to_bold_inherits_bold_and_passes_validator() {
        let doc = LoroDoc::new();
        let sample = json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "Bold", "marks": [{ "type": "bold" }] },
                    { "type": "text", "text": " tail" }
                ]
            }]
        });
        import_prosemirror_json(&doc, &serde_json::to_vec(&sample).unwrap()).unwrap();
        let cid = first_paragraph_text(&doc).id();
        let bob = bob_suggest();
        let bob_doc = fork_peer(&doc);
        let mut shadow = None;

        // Inserting right after "Bold" (offset 4) inherits bold via ExpandType::After.
        let res = build_suggest_text_edit(
            &bob_doc,
            &cid,
            4..4,
            "ed",
            &bob,
            "sug_bold_adj",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        validate_suggest_update(&doc, &mut shadow, &res.update_bytes, &bob, 1_000_000)
            .expect("insertion inheriting ExpandType::After bold must validate");
    }

    #[test]
    fn format_link_href_validation_and_block_bypass_rejections() {
        let (server_doc, cid) = setup_doc_with_text("Read docs here.");
        let bob = bob_suggest();
        let bob_doc = fork_peer(&server_doc);
        let mut shadow = None;

        // Unsafe link href rejected by builder.
        let bad_link = build_suggest_format_edit(
            &bob_doc,
            &cid,
            5..9,
            "link",
            Some(json!({ "href": "javascript:alert(1)" })),
            FormatOp::Add,
            &bob,
            "sug_bad_link",
            1_000,
        );
        assert!(matches!(
            bad_link,
            Err(CoreError::Schema(crate::SchemaError::UnsafeLinkHref(_)))
        ));

        // Safe link href accepted by both builder and server validator.
        let good_link = build_suggest_format_edit(
            &bob_doc,
            &cid,
            5..9,
            "link",
            Some(json!({ "href": "https://paraph.example/docs" })),
            FormatOp::Add,
            &bob,
            "sug_good_link",
            1_000,
        )
        .unwrap();
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &good_link.update_bytes,
            &bob,
            1_000_000,
        )
        .expect("safe link format suggestion must validate");

        // Forged 2-step block bypass: stamping suggestionBlock.op = "insert" on pre-existing paragraph.
        let rogue = fork_peer(&server_doc);
        let vv = rogue.oplog_vv();
        let root = rogue.get_map(ROOT_DOC_KEY);
        let ValueOrContainer::Container(Container::List(children)) =
            root.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing children");
        };
        let ValueOrContainer::Container(Container::Map(para)) = children.get(0).unwrap() else {
            panic!("missing para");
        };
        let ValueOrContainer::Container(Container::Map(attrs)) = para.get(ATTRIBUTES_KEY).unwrap()
        else {
            panic!("missing attrs");
        };
        attrs
            .insert(
                "suggestionBlock",
                json_to_loro_value(&json!({
                    "id": "sug_fake_ins",
                    "authorId": "user:bob",
                    "authorName": "Bob",
                    "createdAt": 1000,
                    "op": "insert"
                })),
            )
            .unwrap();
        rogue.commit();
        let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
        let err =
            validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000).unwrap_err();
        assert!(matches!(
            err,
            SuggestViolation::UnauthorizedBlockMutation(_)
        ));
        assert!(shadow.is_none());
    }

    #[test]
    fn blocker_1_closes_block_bypasses_a_b_and_c() {
        let (server_doc, _cid) = setup_doc_with_text("Baseline paragraph.");
        let bob = bob_suggest();
        let carol = carol_suggest();
        let mut shadow: Option<LoroDoc> = None;

        // Helper: Bob validly inserts a paragraph with suggestionBlock(op = "insert") + marked text.
        let bob_doc = fork_peer(&server_doc);
        let vv = bob_doc.oplog_vv();
        let root = bob_doc.get_map(ROOT_DOC_KEY);
        let ValueOrContainer::Container(Container::List(root_children)) =
            root.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing doc.children");
        };
        let bob_para = root_children.push_container(LoroMap::new()).unwrap();
        bob_para.insert(NODE_NAME_KEY, "paragraph").unwrap();
        let bob_attrs = bob_para
            .insert_container(ATTRIBUTES_KEY, LoroMap::new())
            .unwrap();
        bob_attrs
            .insert(
                "suggestionBlock",
                json_to_loro_value(&json!({
                    "id": "sug_bob_blk",
                    "authorId": "user:bob",
                    "authorName": "Bob",
                    "createdAt": 1_000,
                    "op": "insert"
                })),
            )
            .unwrap();
        let bob_p_children = bob_para
            .insert_container(CHILDREN_KEY, LoroList::new())
            .unwrap();
        let bob_p_text = bob_p_children.push_container(LoroText::new()).unwrap();
        bob_p_text.insert(0, "Bob proposed block").unwrap();
        bob_p_text
            .mark(
                0..18,
                "suggestionInsert:sug_bob_blk",
                make_suggestion_meta("sug_bob_blk", &bob, 1_000, None),
            )
            .unwrap();
        bob_doc.commit();
        let insert_blk_bytes = bob_doc.export(ExportMode::updates(&vv)).unwrap();
        validate_suggest_update(&server_doc, &mut shadow, &insert_blk_bytes, &bob, 1_000_000)
            .expect("honest block insertion by Bob must validate");
        server_doc.import(&insert_blk_bytes).unwrap();

        let bob_para_id = bob_para.id();
        let bob_attrs_id = bob_attrs.id();
        let bob_text_id = bob_p_text.id();

        // Carol adds a nested suggestionDelete inside Bob's inserted block so Bypass A3 can test nested protection.
        let carol_doc = fork_peer(&server_doc);
        let carol_nested = build_suggest_text_edit(
            &carol_doc,
            &bob_text_id,
            4..12,
            "edited",
            &carol,
            "sug_carol_nested",
            &SuggestCoalesceContext::fresh(2_000),
        )
        .unwrap();
        validate_suggest_update(
            &server_doc,
            &mut shadow,
            &carol_nested.update_bytes,
            &carol,
            1_000_000,
        )
        .expect("Carol's nested edit inside Bob's block must validate");
        server_doc.import(&carol_nested.update_bytes).unwrap();
        let pm_before = export_prosemirror_json(&server_doc, ViewProjection::Full).unwrap();

        // Bypass A1: delete("attributes") on own inserted NodeMap to drop suggestionBlock.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_map(bob_para_id.clone())
                .delete(ATTRIBUTES_KEY)
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass A2: replace("attributes") with a fresh empty LoroMap on own inserted NodeMap.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_map(bob_para_id.clone())
                .insert_container(ATTRIBUTES_KEY, LoroMap::new())
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass A3: delete("children") on own inserted NodeMap carrying Carol's nested edit.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_map(bob_para_id.clone())
                .delete(CHILDREN_KEY)
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass A4: nodeName mutation on own inserted NodeMap when another author has nested edits.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_map(bob_para_id.clone())
                .insert(NODE_NAME_KEY, "heading")
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass B1: 2-step downgrade op "insert" -> "attr" (Step 1 itself must be rejected!).
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            rogue
                .get_map(bob_attrs_id.clone())
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_bob_blk",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 2_500,
                        "op": "attr"
                    })),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass B2: valid split textblock cannot be downgraded ("split" -> "attr") or cleared,
        // AND is omitted from AcceptedBaseline!
        {
            let split_server = fork_peer(&server_doc);
            let mut split_shadow: Option<LoroDoc> = None;
            let peer = fork_peer(&split_server);
            let vv = peer.oplog_vv();
            let root = peer.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(children)) =
                root.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let split_para = children.push_container(LoroMap::new()).unwrap();
            split_para.insert(NODE_NAME_KEY, "paragraph").unwrap();
            let s_attrs = split_para
                .insert_container(ATTRIBUTES_KEY, LoroMap::new())
                .unwrap();
            s_attrs
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_bob_split",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 3_000,
                        "op": "split"
                    })),
                )
                .unwrap();
            let s_children = split_para
                .insert_container(CHILDREN_KEY, LoroList::new())
                .unwrap();
            let s_text = s_children.push_container(LoroText::new()).unwrap();
            s_text.insert(0, "Split tail").unwrap();
            s_text
                .mark(
                    0..10,
                    "suggestionInsert:sug_bob_split",
                    make_suggestion_meta("sug_bob_split", &bob, 3_000, None),
                )
                .unwrap();
            peer.commit();
            let split_bytes = peer.export(ExportMode::updates(&vv)).unwrap();
            validate_suggest_update(
                &split_server,
                &mut split_shadow,
                &split_bytes,
                &bob,
                1_000_000,
            )
            .expect("valid textblock split must pass");
            split_server.import(&split_bytes).unwrap();

            // AcceptedBaseline must omit op == "split" blocks (not leak them into baseline!).
            let baseline_json: JsonValue = serde_json::from_slice(
                &export_prosemirror_json(&split_server, ViewProjection::AcceptedBaseline).unwrap(),
            )
            .unwrap();
            assert_eq!(
                baseline_json["content"].as_array().unwrap().len(),
                1,
                "AcceptedBaseline must omit both op=insert and op=split blocks"
            );

            // Clearing op == "split" in place must be rejected.
            let rogue_clear = fork_peer(&split_server);
            let vv_c = rogue_clear.oplog_vv();
            rogue_clear
                .get_map(s_attrs.id())
                .delete("suggestionBlock")
                .unwrap();
            rogue_clear.commit();
            let clear_bytes = rogue_clear.export(ExportMode::updates(&vv_c)).unwrap();
            assert!(matches!(
                validate_suggest_update(
                    &split_server,
                    &mut split_shadow,
                    &clear_bytes,
                    &bob,
                    1_000_000
                ),
                Err(SuggestViolation::UnauthorizedBlockMutation(_))
            ));

            // Downgrading op == "split" -> "attr" must be rejected.
            let rogue_down = fork_peer(&split_server);
            let vv_d = rogue_down.oplog_vv();
            rogue_down
                .get_map(s_attrs.id())
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_bob_split",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 3_100,
                        "op": "attr"
                    })),
                )
                .unwrap();
            rogue_down.commit();
            let down_bytes = rogue_down.export(ExportMode::updates(&vv_d)).unwrap();
            assert!(matches!(
                validate_suggest_update(
                    &split_server,
                    &mut split_shadow,
                    &down_bytes,
                    &bob,
                    1_000_000
                ),
                Err(SuggestViolation::UnauthorizedBlockMutation(_))
            ));
        }

        // Bypass C1: inserting horizontalRule with op == "split" must be rejected.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let root = rogue.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(children)) =
                root.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let hr = children.push_container(LoroMap::new()).unwrap();
            hr.insert(NODE_NAME_KEY, "horizontalRule").unwrap();
            let attrs = hr.insert_container(ATTRIBUTES_KEY, LoroMap::new()).unwrap();
            attrs
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_hr_split",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 4_000,
                        "op": "split"
                    })),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        // Bypass C2: inserting inline image with op == "split" must be rejected.
        {
            let rogue = fork_peer(&server_doc);
            let vv = rogue.oplog_vv();
            let root = rogue.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(children)) =
                root.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let ValueOrContainer::Container(Container::Map(para)) = children.get(0).unwrap() else {
                panic!("missing para");
            };
            let ValueOrContainer::Container(Container::List(p_children)) =
                para.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing p_children");
            };
            let img = p_children.push_container(LoroMap::new()).unwrap();
            img.insert(NODE_NAME_KEY, "image").unwrap();
            let attrs = img
                .insert_container(ATTRIBUTES_KEY, LoroMap::new())
                .unwrap();
            attrs.insert("src", "https://example.com/pic.png").unwrap();
            attrs
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_img_split",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 4_100,
                        "op": "split"
                    })),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&server_doc, &mut shadow, &bytes, &bob, 1_000_000)
                .unwrap_err();
            assert!(matches!(
                err,
                SuggestViolation::UnauthorizedBlockMutation(_)
            ));
            assert!(shadow.is_none());
        }

        assert_eq!(
            export_prosemirror_json(&server_doc, ViewProjection::Full).unwrap(),
            pm_before
        );
    }

    #[test]
    fn empty_textblock_lazy_text_insertion_validates_and_rejects_unmarked() {
        let server_doc = LoroDoc::new();
        let sample = json!({
            "type": "doc",
            "content": [
                { "type": "paragraph" },
                {
                    "type": "table",
                    "content": [{
                        "type": "tableRow",
                        "content": [{
                            "type": "tableCell",
                            "content": [{ "type": "paragraph" }]
                        }]
                    }]
                }
            ]
        });
        import_prosemirror_json(&server_doc, &serde_json::to_vec(&sample).unwrap()).unwrap();
        let bob = bob_suggest();
        let mut shadow: Option<LoroDoc> = None;

        // First paragraph has children.len() == 0 (imported without text).
        let root = server_doc.get_map(ROOT_DOC_KEY);
        let ValueOrContainer::Container(Container::List(children)) =
            root.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing doc.children");
        };
        let ValueOrContainer::Container(Container::Map(empty_para)) = children.get(0).unwrap()
        else {
            panic!("missing empty para");
        };
        let para_cid = empty_para.id();

        let bob_doc = fork_peer(&server_doc);
        let res = build_suggest_text_edit_utf16(
            &bob_doc,
            &para_cid,
            0..0,
            "Hello empty!",
            &bob,
            "sug_empty_1",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .expect("build_suggest_text_edit_utf16 must lazily populate empty textblock");
        validate_suggest_update(&server_doc, &mut shadow, &res.update_bytes, &bob, 1_000_000)
            .expect("lazy LoroText insertion with valid suggestionInsert must validate");
        server_doc.import(&res.update_bytes).unwrap();

        // Unmarked LoroText inserted into empty tableCell paragraph must be rejected.
        let ValueOrContainer::Container(Container::Map(table)) = children.get(1).unwrap() else {
            panic!("missing table");
        };
        let ValueOrContainer::Container(Container::List(t_rows)) = table.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing table rows");
        };
        let ValueOrContainer::Container(Container::Map(row)) = t_rows.get(0).unwrap() else {
            panic!("missing row");
        };
        let ValueOrContainer::Container(Container::List(r_cells)) = row.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing cells");
        };
        let ValueOrContainer::Container(Container::Map(cell)) = r_cells.get(0).unwrap() else {
            panic!("missing cell");
        };
        let ValueOrContainer::Container(Container::List(c_children)) =
            cell.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing cell children");
        };
        let ValueOrContainer::Container(Container::Map(cell_para)) = c_children.get(0).unwrap()
        else {
            panic!("missing cell para");
        };
        let cell_para_children_cid = match cell_para.get(CHILDREN_KEY).unwrap() {
            ValueOrContainer::Container(Container::List(l)) => l.id(),
            _ => panic!("missing cell para children list"),
        };

        let rogue = fork_peer(&server_doc);
        let vv = rogue.oplog_vv();
        let rogue_text = rogue
            .get_list(cell_para_children_cid)
            .push_container(LoroText::new())
            .unwrap();
        rogue_text.insert(0, "unmarked cell text").unwrap();
        rogue.commit();
        let bad_bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
        let err = validate_suggest_update(&server_doc, &mut shadow, &bad_bytes, &bob, 1_000_000)
            .unwrap_err();
        assert!(matches!(err, SuggestViolation::UnmarkedInsertion(_)));
    }

    #[test]
    fn withdraw_own_suggestion_is_atomic_on_later_paragraph_failure() {
        let doc = LoroDoc::new();
        let sample = json!({
            "type": "doc",
            "content": [
                { "type": "paragraph", "content": [{ "type": "text", "text": "Para one: " }] },
                { "type": "paragraph", "content": [{ "type": "text", "text": "Para two: " }] }
            ]
        });
        import_prosemirror_json(&doc, &serde_json::to_vec(&sample).unwrap()).unwrap();
        let bob = bob_suggest();
        let carol = carol_suggest();

        let root = doc.get_map(ROOT_DOC_KEY);
        let ValueOrContainer::Container(Container::List(children)) =
            root.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing children");
        };
        let get_para_text = |idx: usize| -> LoroText {
            let ValueOrContainer::Container(Container::Map(p)) = children.get(idx).unwrap() else {
                panic!("missing para {idx}");
            };
            let ValueOrContainer::Container(Container::List(pc)) = p.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing p.children");
            };
            let ValueOrContainer::Container(Container::Text(t)) = pc.get(0).unwrap() else {
                panic!("missing text");
            };
            t
        };

        // Bob inserts spans sharing sug_multi in BOTH paragraph 1 and paragraph 2.
        let t1 = get_para_text(0);
        let t2 = get_para_text(1);
        t1.insert(10, "first").unwrap();
        t1.mark(
            10..15,
            "suggestionInsert:sug_multi",
            make_suggestion_meta("sug_multi", &bob, 1_000, None),
        )
        .unwrap();
        t2.insert(10, "second").unwrap();
        t2.mark(
            10..16,
            "suggestionInsert:sug_multi",
            make_suggestion_meta("sug_multi", &bob, 1_000, None),
        )
        .unwrap();
        doc.commit();

        // Carol attaches a nested suggestionDelete on paragraph 2's span.
        build_suggest_text_edit(
            &doc,
            &t2.id(),
            10..16,
            "",
            &carol,
            "sug_carol_block",
            &SuggestCoalesceContext::fresh(2_000),
        )
        .unwrap();

        let snap_before = doc.export(ExportMode::Snapshot).unwrap();
        let pm_before = export_prosemirror_json(&doc, ViewProjection::Full).unwrap();

        let err = withdraw_own_suggestion(&doc, "sug_multi", &bob)
            .expect_err("withdraw must fail due to Carol's nested edit in paragraph 2");
        assert!(matches!(err, CoreError::PermissionDenied(_)));

        // Even after a subsequent commit, paragraph 1 MUST NOT have lost "first"!
        doc.commit();
        let snap_after = doc.export(ExportMode::Snapshot).unwrap();
        let pm_after = export_prosemirror_json(&doc, ViewProjection::Full).unwrap();
        assert_eq!(snap_before, snap_after);
        assert_eq!(pm_before, pm_after);
        assert_eq!(get_para_text(0).to_string(), "Para one: first");
    }

    #[test]
    fn surviving_left_neighbor_tracking_accepts_honest_merge_and_rejects_deleted_bold_forge() {
        // Part 1: Honest sequence from review:
        // Alice suggests "hello" -> Bob replaces "o" -> "a" -> after 5s Bob types "!" ->
        // Bob selects "a!" and replaces with "?".
        let (server_doc, cid) = setup_doc_with_text("");
        let alice = alice_edit();
        let bob = bob_suggest();
        let mut shadow: Option<LoroDoc> = None;

        let alice_doc = fork_peer(&server_doc);
        let a1 = build_suggest_text_edit(
            &alice_doc,
            &cid,
            0..0,
            "hello",
            &alice,
            "sug_a",
            &SuggestCoalesceContext::fresh(1_000),
        )
        .unwrap();
        server_doc.import(&a1.update_bytes).unwrap();

        let bob_doc = fork_peer(&server_doc);
        let b1 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            4..5,
            "a",
            &bob,
            "sug_b1",
            &SuggestCoalesceContext::fresh(2_000),
        )
        .unwrap();
        assert_eq!(b1.parent_id.as_deref(), Some("sug_a"));
        validate_suggest_update(&server_doc, &mut shadow, &b1.update_bytes, &bob, 1_000_000)
            .expect("Bob replacing 'o' -> 'a' must validate");
        server_doc.import(&b1.update_bytes).unwrap();

        // After 5s window expires, Bob types "!" at offset 6 -> sug_b2(parent=None).
        let b2 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            6..6,
            "!",
            &bob,
            "sug_b2",
            &SuggestCoalesceContext::with_active("sug_b1", 2_000, 10_000),
        )
        .unwrap();
        assert_eq!(b2.sug_id, "sug_b2");
        assert_eq!(b2.parent_id, None);
        validate_suggest_update(&server_doc, &mut shadow, &b2.update_bytes, &bob, 1_000_000)
            .expect("Bob typing '!' after 5s must validate");
        server_doc.import(&b2.update_bytes).unwrap();

        // Bob selects "a!" (5..7) and replaces with "?" -> sug_b3(parent=sug_a).
        let b3 = build_suggest_text_edit(
            &bob_doc,
            &cid,
            5..7,
            "?",
            &bob,
            "sug_b3",
            &SuggestCoalesceContext::fresh(11_000),
        )
        .unwrap();
        assert_eq!(b3.sug_id, "sug_b3");
        assert_eq!(b3.parent_id.as_deref(), Some("sug_a"));
        validate_suggest_update(&server_doc, &mut shadow, &b3.update_bytes, &bob, 1_000_000)
            .expect(
                "replacing 'a!' with '?' must validate via surviving left neighbor / deleted span",
            );
        server_doc.import(&b3.update_bytes).unwrap();
        assert_eq!(first_paragraph_text(&server_doc).to_string(), "hello?");

        // Part 2: Forged `bold` injection on a deleted-bold char surrounded by plain text MUST fail!
        let (bold_server, bold_cid) = setup_doc_with_text("plain  plain");
        {
            // Seed a bold own-insertion by Bob at offset 6 surrounded by plain spaces.
            let t = bold_server.get_text(bold_cid.clone());
            t.insert(6, "B").unwrap();
            t.mark(6..7, "bold", LoroValue::Map(Default::default()))
                .unwrap();
            t.mark(
                6..7,
                "suggestionInsert:sug_bob_bold",
                make_suggestion_meta("sug_bob_bold", &bob, 1_000, None),
            )
            .unwrap();
            bold_server.commit();
        }
        let mut bold_shadow: Option<LoroDoc> = None;
        let rogue = fork_peer(&bold_server);
        let vv = rogue.oplog_vv();
        let rt = rogue.get_text(bold_cid.clone());
        rt.delete(6, 1).unwrap();
        rt.insert(6, "X").unwrap();
        rt.mark(6..7, "bold", LoroValue::Map(Default::default()))
            .unwrap();
        rt.mark(
            6..7,
            "suggestionInsert:sug_forged_bold",
            make_suggestion_meta("sug_forged_bold", &bob, 2_000, None),
        )
        .unwrap();
        rogue.commit();
        let forged_bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
        let err = validate_suggest_update(
            &bold_server,
            &mut bold_shadow,
            &forged_bytes,
            &bob,
            1_000_000,
        )
        .unwrap_err();
        assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
    }

    #[test]
    fn minor_1_and_2_and_nit_1_codeblock_format_empty_link_and_size_hint() {
        let doc = LoroDoc::new();
        let sample = json!({
            "type": "doc",
            "content": [
                { "type": "paragraph", "content": [{ "type": "text", "text": "Read docs." }] },
                { "type": "codeBlock", "attrs": { "language": "rust" }, "content": [{ "type": "text", "text": "let x = 1;" }] }
            ]
        });
        import_prosemirror_json(&doc, &serde_json::to_vec(&sample).unwrap()).unwrap();
        let bob = bob_suggest();
        let mut shadow: Option<LoroDoc> = None;

        let root = doc.get_map(ROOT_DOC_KEY);
        let ValueOrContainer::Container(Container::List(children)) =
            root.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing children");
        };
        let para_cid = first_paragraph_text(&doc).id();
        let ValueOrContainer::Container(Container::Map(cb)) = children.get(1).unwrap() else {
            panic!("missing codeBlock");
        };
        let ValueOrContainer::Container(Container::List(cb_children)) =
            cb.get(CHILDREN_KEY).unwrap()
        else {
            panic!("missing codeBlock children");
        };
        let ValueOrContainer::Container(Container::Text(cb_text)) = cb_children.get(0).unwrap()
        else {
            panic!("missing codeBlock text");
        };
        let cb_cid = cb_text.id();

        // Minor 1a: Newly inserted text inside an existing codeBlock carrying suggestionFormat must fail.
        {
            let rogue = fork_peer(&doc);
            let vv = rogue.oplog_vv();
            let t = rogue.get_text(cb_cid.clone());
            t.insert(0, "pub ").unwrap();
            t.mark(
                0..4,
                "suggestionInsert:sug_cb_ins",
                make_suggestion_meta("sug_cb_ins", &bob, 1_000, None),
            )
            .unwrap();
            t.mark(
                0..4,
                "suggestionFormat:sug_cb_fmt:bold",
                make_suggestion_format_meta(
                    "sug_cb_fmt",
                    &bob,
                    1_000,
                    None,
                    FormatOp::Add,
                    "bold",
                    None,
                ),
            )
            .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err =
                validate_suggest_update(&doc, &mut shadow, &bytes, &bob, 1_000_000).unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
        }

        // Minor 1b: Newly inserted codeBlock containing text with suggestionFormat must fail.
        {
            let rogue = fork_peer(&doc);
            let vv = rogue.oplog_vv();
            let r = rogue.get_map(ROOT_DOC_KEY);
            let ValueOrContainer::Container(Container::List(ch)) = r.get(CHILDREN_KEY).unwrap()
            else {
                panic!("missing children");
            };
            let new_cb = ch.push_container(LoroMap::new()).unwrap();
            new_cb.insert(NODE_NAME_KEY, "codeBlock").unwrap();
            let attrs = new_cb
                .insert_container(ATTRIBUTES_KEY, LoroMap::new())
                .unwrap();
            attrs
                .insert(
                    "suggestionBlock",
                    json_to_loro_value(&json!({
                        "id": "sug_new_cb",
                        "authorId": "user:bob",
                        "authorName": "Bob",
                        "createdAt": 1_000,
                        "op": "insert"
                    })),
                )
                .unwrap();
            let n_ch = new_cb
                .insert_container(CHILDREN_KEY, LoroList::new())
                .unwrap();
            let n_t = n_ch.push_container(LoroText::new()).unwrap();
            n_t.insert(0, "fn f() {}").unwrap();
            n_t.mark(
                0..9,
                "suggestionInsert:sug_new_cb",
                make_suggestion_meta("sug_new_cb", &bob, 1_000, None),
            )
            .unwrap();
            n_t.mark(
                0..2,
                "suggestionFormat:sug_new_cb_fmt:bold",
                make_suggestion_format_meta(
                    "sug_new_cb_fmt",
                    &bob,
                    1_000,
                    None,
                    FormatOp::Add,
                    "bold",
                    None,
                ),
            )
            .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err =
                validate_suggest_update(&doc, &mut shadow, &bytes, &bob, 1_000_000).unwrap_err();
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
        }

        // Minor 2: Empty href and backslash protocol-relative href rejected by builder and validator.
        for bad_href in ["", "   ", "/\\evil.example/phish", "\\/evil.example"] {
            let bob_doc = fork_peer(&doc);
            let res = build_suggest_format_edit(
                &bob_doc,
                &para_cid,
                0..4,
                "link",
                Some(json!({ "href": bad_href })),
                FormatOp::Add,
                &bob,
                "sug_bad_href",
                1_000,
            );
            assert!(
                matches!(
                    res,
                    Err(CoreError::Schema(crate::SchemaError::UnsafeLinkHref(_)))
                ),
                "builder must reject bad href '{bad_href}'"
            );

            let rogue = fork_peer(&doc);
            let vv = rogue.oplog_vv();
            let href_val = json!({ "href": bad_href });
            rogue
                .get_text(para_cid.clone())
                .mark(
                    0..4,
                    "suggestionFormat:sug_bad_href:link",
                    make_suggestion_format_meta(
                        "sug_bad_href",
                        &bob,
                        1_000,
                        None,
                        FormatOp::Add,
                        "link",
                        Some(&href_val),
                    ),
                )
                .unwrap();
            rogue.commit();
            let bytes = rogue.export(ExportMode::updates(&vv)).unwrap();
            let err = validate_suggest_update(&doc, &mut shadow, &bytes, &bob, 1_000_000)
                .expect_err(&format!("validator must reject bad href '{bad_href}'"));
            assert!(matches!(err, SuggestViolation::UnauthorizedMarkChange(_)));
        }

        // Nit 1: validate_suggest_update_with_size_hint skips Snapshot export under headroom and
        // computes exact_snapshot_bytes when crossing headroom.
        let bob_doc = fork_peer(&doc);
        let edit = build_suggest_text_edit(
            &bob_doc,
            &para_cid,
            0..0,
            "Hi ",
            &bob,
            "sug_hint",
            &SuggestCoalesceContext::fresh(3_000),
        )
        .unwrap();
        let fast = validate_suggest_update_with_size_hint(
            &doc,
            &mut shadow,
            &edit.update_bytes,
            &bob,
            1_000_000,
            Some(500),
        )
        .expect("fast path under headroom");
        assert_eq!(fast.exact_snapshot_bytes, None);

        let mut shadow_exact = None;
        let exact = validate_suggest_update_with_size_hint(
            &doc,
            &mut shadow_exact,
            &edit.update_bytes,
            &bob,
            1_000_000,
            Some(999_000),
        )
        .expect("near-headroom path computes exact snapshot bytes");
        assert!(exact
            .exact_snapshot_bytes
            .is_some_and(|n| n > 0 && n < 1_000_000));
    }
}
