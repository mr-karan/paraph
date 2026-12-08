use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;

use loro::{
    CommitOptions, Container, ContainerID, ContainerTrait, LoroDoc, LoroList, LoroMap, LoroText,
    LoroValue, ValueOrContainer,
};
use serde::Serialize;

use crate::error::CoreError;
use crate::schema::{
    block_groups, block_op, block_source_digest, block_suggestion, clear_loro_map,
    configure_loro_styles, export_node_to_pm_value, get_or_insert_list, is_safe_link_href,
    node_attrs, node_children, populate_children_from_pm, previous_block_state, read_node_name,
    validate_doc_schema, BlockOp, BlockReplacement, ViewProjection, CHILDREN_KEY, NODE_NAME_KEY,
    ROOT_DOC_KEY, SUGGESTION_BLOCK_KEY,
};
use crate::suggest::{extract_parent_id, extract_str_field, is_active_mark_value, validate_sug_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    Insert,
    Delete,
    Replace,
    Format,
    BlockInsert,
    BlockDelete,
    BlockSplit,
    BlockJoin,
    BlockAttr,
    MultiBlock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionSummary {
    pub id: String,
    pub parent_id: Option<String>,
    pub author_id: String,
    pub author_name: String,
    pub created_at: i64,
    pub kind: SuggestionKind,
    pub summary_text: String,
    #[serde(serialize_with = "serialize_container_id")]
    pub anchor_container_id: ContainerID,
    pub block_count: usize,
    pub child_ids: Vec<String>,
}

fn serialize_container_id<S: serde::Serializer>(
    id: &ContainerID,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionOutcome {
    pub sug_id: String,
    pub cascaded_child_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkResolutionOutcome {
    pub resolutions: Vec<ResolutionOutcome>,
    pub skipped: Vec<SkippedResolution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedResolution {
    pub sug_id: String,
    pub reason: String,
}

#[derive(Clone, Copy)]
enum InlineOp<'a> {
    Insert,
    Delete,
    Format(&'a str),
}

fn inline_op(key: &str) -> Option<(&str, InlineOp<'_>)> {
    if let Some(id) = key.strip_prefix("suggestionInsert:") {
        Some((id, InlineOp::Insert))
    } else if let Some(id) = key.strip_prefix("suggestionDelete:") {
        Some((id, InlineOp::Delete))
    } else {
        let (id, mark) = key.strip_prefix("suggestionFormat:")?.split_once(':')?;
        Some((id, InlineOp::Format(mark)))
    }
}

fn set_field(value: &LoroValue, key: &str, field: LoroValue) -> LoroValue {
    let mut fields = match value {
        LoroValue::Map(fields) => (**fields).clone(),
        _ => Default::default(),
    };
    fields.insert(key.to_owned(), field);
    LoroValue::Map(fields.into())
}

fn parent_id(value: &LoroValue) -> Option<String> {
    extract_parent_id(value).ok().flatten()
}

fn with_parent(value: &LoroValue, parent: Option<String>) -> LoroValue {
    set_field(
        value,
        "parentId",
        parent.map_or(LoroValue::Null, Into::into),
    )
}

fn without_block_fields(meta: &LoroValue) -> LoroValue {
    let LoroValue::Map(fields) = meta else {
        return meta.clone();
    };
    let mut fields = (**fields).clone();
    for field in [
        "op",
        "previousType",
        "previousAttrs",
        "sourceDigest",
        "sourceGroup",
    ] {
        fields.remove(field);
    }
    LoroValue::Map(fields.into())
}

struct OpenSuggestion {
    anchor: ContainerID,
    ordinal: usize,
    meta: LoroValue,
    insertion_meta: Option<LoroValue>,
    parents: BTreeSet<String>,
    has_root_occurrence: bool,
    authors: BTreeSet<String>,
    nodes: HashSet<ContainerID>,
    block_ops: Vec<BlockOp>,
    inserted: String,
    deleted: String,
    format: Option<String>,
}

type Suggestions = BTreeMap<String, OpenSuggestion>;

fn register<'a>(
    index: &'a mut Suggestions,
    id: &str,
    value: &LoroValue,
    anchor: ContainerID,
    block: ContainerID,
) -> &'a mut OpenSuggestion {
    let ordinal = index.len();
    let open = index
        .entry(id.to_owned())
        .or_insert_with(|| OpenSuggestion {
            anchor,
            ordinal,
            meta: value.clone(),
            insertion_meta: None,
            parents: BTreeSet::new(),
            has_root_occurrence: false,
            authors: BTreeSet::new(),
            nodes: HashSet::new(),
            block_ops: Vec::new(),
            inserted: String::new(),
            deleted: String::new(),
            format: None,
        });
    open.nodes.insert(block);
    if let Some(author) = extract_str_field(value, "authorId") {
        open.authors.insert(author.to_owned());
    }
    if let Some(parent) = parent_id(value) {
        open.parents.insert(parent);
    } else {
        open.has_root_occurrence = true;
    }
    open
}

fn visit_runs(text: &LoroText, mut visit: impl FnMut(Range<usize>, &str, &loro::LoroMapValue)) {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        return;
    };
    let mut position = 0;
    for run in runs.iter() {
        let LoroValue::Map(run) = run else { continue };
        let Some(LoroValue::String(content)) = run.get("insert") else {
            continue;
        };
        let end = position + content.chars().count();
        if let Some(LoroValue::Map(attrs)) = run.get("attributes") {
            visit(position..end, content, attrs);
        }
        position = end;
    }
}

fn collect_node(
    node: &LoroMap,
    index: &mut Suggestions,
    filter: &impl Fn(&str) -> bool,
    enclosing_group: Option<&str>,
) {
    let mut group = None;
    if let Some(value) = block_suggestion(node) {
        if let (Some(id), Some(op)) = (extract_str_field(&value, "id"), block_op(&value)) {
            if filter(id) {
                let open = register(index, id, &value, node.id(), node.id());
                if enclosing_group != Some(id) {
                    open.block_ops.push(op);
                }
            }
            if op.is_insertion() {
                group = Some(id.to_owned());
            }
        }
    }
    let Some(children) = node_children(node) else {
        return;
    };
    for i in 0..children.len() {
        match children.get(i) {
            Some(ValueOrContainer::Container(Container::Map(child))) => {
                collect_node(&child, index, filter, group.as_deref().or(enclosing_group));
            }
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                visit_runs(&text, |_, content, attrs| {
                    // Loro value maps have no stable iteration order.
                    let marks: BTreeMap<_, _> = attrs.iter().collect();
                    for (key, value) in marks {
                        if !is_active_mark_value(value) {
                            continue;
                        }
                        let Some((id, op)) = inline_op(key) else {
                            continue;
                        };
                        if !filter(id) {
                            continue;
                        }
                        let open = register(index, id, value, text.id(), node.id());
                        match op {
                            InlineOp::Insert => {
                                open.insertion_meta.get_or_insert_with(|| value.clone());
                                open.inserted.push_str(content);
                            }
                            InlineOp::Delete => open.deleted.push_str(content),
                            InlineOp::Format(mark) => {
                                let action = if extract_str_field(value, "op") == Some("remove") {
                                    "Remove"
                                } else {
                                    "Add"
                                };
                                let label = match mark {
                                    "bold" => "Bold",
                                    "italic" => "Italic",
                                    "strike" => "Strike",
                                    "code" => "Code",
                                    "link" => "Link",
                                    _ => "unknown mark",
                                };
                                open.format
                                    .get_or_insert_with(|| format!("Format: {action} {label}"));
                            }
                        }
                    }
                });
            }
            _ => {}
        }
    }
}

fn collect(doc: &LoroDoc) -> Suggestions {
    let mut index = BTreeMap::new();
    collect_node(&doc.get_map(ROOT_DOC_KEY), &mut index, &|_| true, None);
    index
}

pub(crate) fn foreign_suggestion_id(
    baseline: &LoroDoc,
    proposed: &LoroDoc,
    ids: &BTreeSet<String>,
    actor_id: &str,
) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let collect = |doc: &LoroDoc, ids: &BTreeSet<String>| {
        let mut index = BTreeMap::new();
        collect_node(
            &doc.get_map(ROOT_DOC_KEY),
            &mut index,
            &|id| ids.contains(id),
            None,
        );
        index
    };
    let owner = crate::schema::owner_actor_key(actor_id);
    let mut same_account_ids = BTreeSet::new();
    for (id, open) in collect(baseline, ids) {
        for author in &open.authors {
            if crate::schema::owner_actor_key(author) != owner {
                return Some(id);
            }
            if author != actor_id {
                same_account_ids.insert(id.clone());
            }
        }
    }
    // Another actor on the account can withdraw these marks, but new marks
    // under the same suggestion ID would mix two authors on one margin card.
    if same_account_ids.is_empty() {
        return None;
    }
    collect(proposed, &same_account_ids)
        .into_iter()
        .find_map(|(id, open)| open.authors.contains(actor_id).then_some(id))
}

impl OpenSuggestion {
    fn description(&self) -> (SuggestionKind, String, usize) {
        use SuggestionKind::*;
        let inserts = self.block_ops.iter().filter(|op| op.is_insertion()).count();
        let sources = self.block_ops.len() - inserts;
        let count = inserts.max(sources).max(if self.block_ops.is_empty() {
            self.nodes.len()
        } else {
            0
        });
        let (kind, summary) = if self.block_ops.contains(&BlockOp::Split) {
            (BlockSplit, "Split paragraph".to_owned())
        } else if self.block_ops.contains(&BlockOp::Join) {
            (BlockJoin, "Join blocks".to_owned())
        } else if self.block_ops.contains(&BlockOp::Attr) {
            (BlockAttr, "Change block formatting".to_owned())
        } else if sources > 0 && inserts > 0 {
            (MultiBlock, format!("Replace {count} blocks"))
        } else if inserts > 0 {
            (
                if count == 1 { BlockInsert } else { MultiBlock },
                if count == 1 {
                    "Insert block".to_owned()
                } else {
                    format!("Insert {count} blocks")
                },
            )
        } else if sources > 0 {
            (
                if count == 1 { BlockDelete } else { MultiBlock },
                if count == 1 {
                    "Delete block".to_owned()
                } else {
                    format!("Delete {count} blocks")
                },
            )
        } else if !self.inserted.is_empty() && !self.deleted.is_empty() {
            (
                Replace,
                format!("Replace: {:?} -> {:?}", self.deleted, self.inserted),
            )
        } else if !self.inserted.is_empty() {
            (Insert, format!("Add: {:?}", self.inserted))
        } else if !self.deleted.is_empty() {
            (Delete, format!("Delete: {:?}", self.deleted))
        } else {
            (
                Format,
                self.format
                    .clone()
                    .unwrap_or_else(|| "Format text".to_owned()),
            )
        };
        (kind, summary, count)
    }
}

fn child_index(index: &Suggestions) -> BTreeMap<&str, Vec<&str>> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, open) in index {
        for parent in &open.parents {
            children.entry(parent).or_default().push(id);
        }
    }
    children
}

pub fn extract_open_suggestions(doc: &LoroDoc) -> Result<Vec<SuggestionSummary>, CoreError> {
    validate_doc_schema(doc)?;
    let index = collect(doc);
    let children = child_index(&index);
    // register assigns consecutive ordinals in document order.
    let mut ordered = vec![None; index.len()];
    for (id, open) in &index {
        ordered[open.ordinal] = Some((id, open));
    }
    Ok(ordered
        .into_iter()
        .flatten()
        .map(|(id, open)| {
            let (kind, summary_text, block_count) = open.description();
            let created_at = match &open.meta {
                LoroValue::Map(attrs) => match attrs.get("createdAt") {
                    Some(LoroValue::I64(time)) => *time,
                    Some(LoroValue::Double(time)) => *time as i64,
                    _ => 0,
                },
                _ => 0,
            };
            SuggestionSummary {
                id: id.clone(),
                parent_id: open.parents.first().cloned(),
                author_id: extract_str_field(&open.meta, "authorId")
                    .unwrap_or_default()
                    .to_owned(),
                author_name: extract_str_field(&open.meta, "authorName")
                    .unwrap_or_default()
                    .to_owned(),
                created_at,
                kind,
                summary_text,
                anchor_container_id: open.anchor.clone(),
                block_count,
                child_ids: children
                    .get(id.as_str())
                    .into_iter()
                    .flatten()
                    .map(|id| (*id).to_owned())
                    .collect(),
            }
        })
        .collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Accept,
    Reject,
}

struct Resolution<'a> {
    id: &'a str,
    index: &'a Suggestions,
    decision: Decision,
    cascade: BTreeSet<String>,
}

impl Resolution<'_> {
    fn parent_in_run(&self, id: &str, marks: &BTreeMap<String, LoroValue>) -> Option<String> {
        if let Some(meta) = marks
            .iter()
            .find_map(|(key, meta)| (inline_op(key)?.0 == id).then_some(meta))
        {
            return parent_id(meta);
        }
        let open = self.index.get(id)?;
        if !open.has_root_occurrence && open.parents.len() == 1 {
            return open.parents.first().cloned();
        }
        None
    }

    fn rejects_run_mark(&self, id: &str, marks: &BTreeMap<String, LoroValue>) -> bool {
        if self.decision != Decision::Reject || (id != self.id && !self.cascade.contains(id)) {
            return false;
        }
        let mut current = id.to_owned();
        for _ in 0..=self.cascade.len() {
            if current == self.id {
                return true;
            }
            let Some(parent) = self.parent_in_run(&current, marks) else {
                return false;
            };
            current = parent;
        }
        false
    }

    fn parent_insertion(&self, meta: &LoroValue) -> Option<(String, LoroValue)> {
        let parent = parent_id(meta)?;
        let open = self.index.get(&parent)?;
        Some((
            parent,
            open.insertion_meta.as_ref().unwrap_or(&open.meta).clone(),
        ))
    }

    fn resolve_text(&self, text: &LoroText) -> Result<(), CoreError> {
        let mut runs = Vec::new();
        visit_runs(text, |range, _, attrs| {
            let marks: BTreeMap<_, _> = attrs
                .iter()
                .filter(|(key, value)| is_active_mark_value(value) && inline_op(key).is_some())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            if !marks.is_empty() {
                runs.push((range, marks));
            }
        });
        for (range, marks) in runs.into_iter().rev() {
            if marks.keys().any(|key| match inline_op(key) {
                Some((id, InlineOp::Insert)) => self.rejects_run_mark(id, &marks),
                Some((id, InlineOp::Delete)) => id == self.id && self.decision == Decision::Accept,
                _ => false,
            }) {
                text.delete(range.start, range.len())?;
                continue;
            }
            for (key, meta) in &marks {
                let Some((id, op)) = inline_op(key) else {
                    continue;
                };
                if id == self.id || self.rejects_run_mark(id, &marks) {
                    if self.decision == Decision::Accept {
                        match op {
                            InlineOp::Insert => {
                                if let Some((parent, parent_meta)) = self.parent_insertion(meta) {
                                    text.mark(
                                        range.clone(),
                                        &format!("suggestionInsert:{parent}"),
                                        without_block_fields(&parent_meta),
                                    )?;
                                }
                            }
                            InlineOp::Format(mark) => {
                                apply_format(text, range.clone(), mark, meta)?
                            }
                            InlineOp::Delete => {}
                        }
                    }
                    text.unmark(range.clone(), key)?;
                } else if parent_id(meta).as_deref() == Some(self.id) {
                    let grandparent = self.parent_in_run(self.id, &marks);
                    text.mark(range.clone(), key, with_parent(meta, grandparent))?;
                }
            }
        }
        Ok(())
    }

    fn resolve_block(
        &self,
        node: &LoroMap,
        siblings: &LoroList,
        index: usize,
        replacement: Option<&BlockReplacement>,
        replacement_group: Option<&str>,
    ) -> Result<bool, CoreError> {
        let Some(value) = block_suggestion(node) else {
            return Ok(false);
        };
        let (Some(id), Some(op)) = (extract_str_field(&value, "id"), block_op(&value)) else {
            return Ok(false);
        };
        let attrs = node_attrs(node).expect("block suggestion has attributes");
        let source_digest = extract_str_field(&value, "sourceDigest");
        let source_group = extract_str_field(&value, "sourceGroup");
        let has_replacement = replacement.is_some();
        if id == self.id && self.decision == Decision::Accept {
            if op.is_insertion() && source_group.is_some() && source_group != replacement_group {
                return Err(CoreError::InvalidInput(format!(
                    "suggestion '{id}' conflicts with changes to its source block range"
                )));
            }
            if !op.is_insertion()
                && (has_replacement || source_digest.is_some())
                && source_digest != Some(block_source_digest(node)?.as_str())
            {
                return Err(CoreError::InvalidInput(format!(
                    "suggestion '{id}' conflicts with changes to its source block"
                )));
            }
            if !op.is_insertion()
                && source_group.is_some()
                && source_group != replacement.map(|replacement| replacement.source_group.as_str())
            {
                return Err(CoreError::InvalidInput(format!(
                    "suggestion '{id}' conflicts with changes to its source block range"
                )));
            }
            if op == BlockOp::Join
                && !has_replacement
                && !append_to_previous_textblock(node, siblings, index)?
            {
                return Err(CoreError::InvalidInput(
                    "join needs adjacent text blocks".to_owned(),
                ));
            }
            if matches!(op, BlockOp::Delete | BlockOp::Join)
                || (op == BlockOp::Attr && has_replacement)
            {
                return Ok(true);
            }
            if op.is_insertion() {
                if let Some((_, parent_meta)) = self.parent_insertion(&value) {
                    attrs.insert(
                        SUGGESTION_BLOCK_KEY,
                        set_field(
                            &without_block_fields(&parent_meta),
                            "op",
                            BlockOp::Insert.as_str().into(),
                        ),
                    )?;
                    return Ok(false);
                }
            }
            attrs.delete(SUGGESTION_BLOCK_KEY)?;
        } else if self.decision == Decision::Reject
            && (id == self.id || parent_id(&value).as_deref() == Some(self.id))
        {
            if op.is_insertion() {
                return Ok(true);
            }
            if op == BlockOp::Attr && !has_replacement && source_group.is_none() {
                let (previous_type, previous_attrs) = previous_block_state(&value);
                if let Some(previous_type) = previous_type {
                    node.insert(NODE_NAME_KEY, previous_type)?;
                }
                if let Some(previous_attrs) = previous_attrs {
                    clear_loro_map(&attrs)?;
                    for (key, value) in previous_attrs.iter() {
                        attrs.insert(key, value.clone())?;
                    }
                }
            }
            attrs.delete(SUGGESTION_BLOCK_KEY)?;
        } else if parent_id(&value).as_deref() == Some(self.id) {
            let grandparent = self.index[self.id].parents.first().cloned();
            attrs.insert(SUGGESTION_BLOCK_KEY, with_parent(&value, grandparent))?;
        }
        Ok(false)
    }

    fn resolve_children(&self, children: &LoroList) -> Result<(), CoreError> {
        let groups = block_groups(children);
        for i in (0..children.len()).rev() {
            match children.get(i) {
                Some(ValueOrContainer::Container(Container::Map(node))) => {
                    if self.resolve_block(
                        &node,
                        children,
                        i,
                        groups.sources.get(&i),
                        groups.replacements.get(&i).map(String::as_str),
                    )? {
                        children.delete(i, 1)?;
                    } else if let Some(grandchildren) = node_children(&node) {
                        self.resolve_children(&grandchildren)?;
                    }
                }
                Some(ValueOrContainer::Container(Container::Text(text))) => {
                    self.resolve_text(&text)?
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn append_to_previous_textblock(
    node: &LoroMap,
    siblings: &LoroList,
    index: usize,
) -> Result<bool, CoreError> {
    let previous = index.checked_sub(1).and_then(|index| siblings.get(index));
    let Some(ValueOrContainer::Container(Container::Map(previous))) = previous else {
        return Ok(false);
    };
    for block in [&previous, node] {
        if !matches!(read_node_name(block)?.as_str(), "paragraph" | "heading") {
            return Ok(false);
        }
    }
    let pm = export_node_to_pm_value(node, ViewProjection::Full)?
        .expect("full projection preserves nodes");
    let children = get_or_insert_list(&previous, CHILDREN_KEY)?;
    populate_children_from_pm(&children, pm.get("content"))?;
    Ok(true)
}

fn apply_format(
    text: &LoroText,
    range: Range<usize>,
    mark: &str,
    meta: &LoroValue,
) -> Result<(), CoreError> {
    match extract_str_field(meta, "op") {
        Some("remove") => text.unmark(range, mark)?,
        Some("add") => {
            let attrs = match meta {
                LoroValue::Map(fields) => fields.get("markAttrs"),
                _ => None,
            };
            if mark == "link"
                && !attrs.is_some_and(|attrs| {
                    extract_str_field(attrs, "href")
                        .is_some_and(|href| !href.is_empty() && is_safe_link_href(href))
                })
            {
                return Err(CoreError::InvalidInput(
                    "link suggestion requires a safe href".to_owned(),
                ));
            }
            let value = attrs
                .filter(|attrs| matches!(attrs, LoroValue::Map(_)))
                .cloned()
                .unwrap_or(LoroValue::Bool(true));
            text.mark(range, mark, value)?;
        }
        _ => {
            return Err(CoreError::InvalidInput(
                "invalid format suggestion operation".to_owned(),
            ))
        }
    }
    Ok(())
}

fn resolve_one(
    doc: &LoroDoc,
    index: &Suggestions,
    id: &str,
    decision: Decision,
) -> Result<ResolutionOutcome, CoreError> {
    if !index.contains_key(id) {
        return Err(CoreError::InvalidInput(format!(
            "suggestion '{id}' was not found"
        )));
    }
    let mut cascade = BTreeSet::new();
    if decision == Decision::Reject {
        let children = child_index(index);
        let mut pending = vec![id];
        while let Some(parent) = pending.pop() {
            if let Some(child_ids) = children.get(parent) {
                for &child in child_ids {
                    if child != id && cascade.insert(child.to_owned()) {
                        pending.push(child);
                    }
                }
            }
        }
    }
    let resolution = Resolution {
        id,
        index,
        decision,
        cascade,
    };
    let children =
        node_children(&doc.get_map(ROOT_DOC_KEY)).expect("validated document has children");
    resolution.resolve_children(&children)?;
    Ok(ResolutionOutcome {
        sug_id: id.to_owned(),
        cascaded_child_ids: resolution.cascade.into_iter().collect(),
    })
}

fn finish_resolution(doc: &LoroDoc) -> Result<(), CoreError> {
    let children = node_children(&doc.get_map(ROOT_DOC_KEY)).expect("document has children");
    if children.is_empty() {
        crate::schema::insert_pm_node(&children, 0, &serde_json::json!({"type": "paragraph"}))?;
    }
    validate_doc_schema(doc)?;
    Ok(())
}

fn plan_bulk(
    trial: &LoroDoc,
    decision: Decision,
    isolate_failures: bool,
) -> Result<(Vec<String>, Vec<SkippedResolution>), CoreError> {
    let mut index = collect(trial);
    let mut skipped = Vec::new();
    let mut applied = Vec::new();
    let mut failed = BTreeSet::new();
    loop {
        let children = child_index(&index);
        let next = index
            .iter()
            .filter(|(id, _)| !failed.contains(*id))
            .filter(|(id, open)| match decision {
                Decision::Accept => children
                    .get(id.as_str())
                    .is_none_or(|children| children.iter().all(|child| failed.contains(*child))),
                Decision::Reject => open
                    .parents
                    .iter()
                    .all(|parent| !index.contains_key(parent) || failed.contains(parent)),
            })
            .min_by_key(|(_, open)| open.ordinal);
        let Some((id, _)) = next else {
            for id in index.keys().filter(|id| !failed.contains(*id)) {
                skipped.push(SkippedResolution {
                    sug_id: id.clone(),
                    reason: "suggestions have cyclic parent links".into(),
                });
            }
            break;
        };
        let check = |candidate: &LoroDoc| {
            resolve_one(candidate, &index, id, decision)?;
            finish_resolution(candidate)
        };
        let result = if isolate_failures {
            let candidate = trial.fork();
            configure_loro_styles(&candidate);
            check(&candidate)
        } else {
            check(trial)
        };
        match result {
            Ok(()) => {
                if isolate_failures {
                    check(trial)?;
                }
                applied.push(id.clone());
                index = collect(trial);
            }
            Err(error) if !isolate_failures => return Err(error),
            Err(error) => {
                failed.insert(id.clone());
                skipped.push(SkippedResolution {
                    sug_id: id.clone(),
                    reason: error.to_string(),
                });
            }
        }
    }
    Ok((applied, skipped))
}

fn resolve(
    doc: &LoroDoc,
    id: Option<&str>,
    decision: Decision,
) -> Result<BulkResolutionOutcome, CoreError> {
    validate_doc_schema(doc)?;
    if let Some(id) = id {
        validate_sug_id(id)?;
    }
    if doc.is_detached() {
        return Err(CoreError::InvalidInput(
            "cannot resolve suggestions on a detached document".to_owned(),
        ));
    }
    let trial = doc.fork();
    configure_loro_styles(&trial);
    let (applied, skipped) = if let Some(id) = id {
        resolve_one(&trial, &collect(&trial), id, decision)?;
        finish_resolution(&trial)?;
        (vec![id.to_owned()], Vec::new())
    } else {
        match plan_bulk(&trial, decision, false) {
            Ok(plan) => plan,
            Err(_) => {
                // A failed edit can leave its trial partially changed. Retry from the original.
                let retry = doc.fork();
                configure_loro_styles(&retry);
                plan_bulk(&retry, decision, true)?
            }
        }
    };
    configure_loro_styles(doc);
    let mut resolutions = Vec::new();
    for id in applied {
        resolutions.push(resolve_one(doc, &collect(doc), &id, decision)?);
        finish_resolution(doc)?;
    }
    let outcome = BulkResolutionOutcome {
        resolutions,
        skipped,
    };
    if !outcome.resolutions.is_empty() {
        doc.commit_with(CommitOptions::new().origin("suggestion:resolve"));
    }
    Ok(outcome)
}

pub fn accept_suggestion(doc: &LoroDoc, sug_id: &str) -> Result<ResolutionOutcome, CoreError> {
    Ok(resolve(doc, Some(sug_id), Decision::Accept)?
        .resolutions
        .remove(0))
}

pub fn reject_suggestion(doc: &LoroDoc, sug_id: &str) -> Result<ResolutionOutcome, CoreError> {
    Ok(resolve(doc, Some(sug_id), Decision::Reject)?
        .resolutions
        .remove(0))
}

pub fn accept_all_suggestions(doc: &LoroDoc) -> Result<BulkResolutionOutcome, CoreError> {
    resolve(doc, None, Decision::Accept)
}

pub fn reject_all_suggestions(doc: &LoroDoc) -> Result<BulkResolutionOutcome, CoreError> {
    resolve(doc, None, Decision::Reject)
}
