use loro::{LoroList, ToJson};
use serde_json::{json, Map as JsonMap};

use super::*;
use crate::schema::{
    block_suggestion, export_node_to_pm_value, insert_pm_node, node_attrs, node_children,
    source_group_digest, BlockOp, ViewProjection, SUGGESTION_BLOCK_KEY,
};

fn invalid(message: &str) -> CoreError {
    CoreError::InvalidInput(message.to_owned())
}

fn child_blocks(list: &LoroList, range: Range<usize>) -> Result<Vec<LoroMap>, CoreError> {
    if range.start >= range.end || range.end > list.len() {
        return Err(invalid("expected a non-empty range of sibling blocks"));
    }
    range
        .map(|idx| match list.get(idx) {
            Some(ValueOrContainer::Container(Container::Map(node)))
                if !matches!(
                    read_node_name(&node)?.as_str(),
                    "hardBreak" | "image" | "footnoteReference"
                ) =>
            {
                Ok(node)
            }
            _ => Err(invalid("range must contain only blocks")),
        })
        .collect()
}

fn sibling_list(doc: &LoroDoc, id: &ContainerID) -> Result<LoroList, CoreError> {
    match collect_reachable_containers(doc).get(id) {
        Some(ContainerRole::NodeChildrenList {
            owner_node_name,
            insertion: None,
            ..
        }) if !is_textblock_node_name(owner_node_name) && !has_pending_source(doc, id) => {
            Ok(doc.get_list(id.clone()))
        }
        _ => Err(invalid(
            "expected a reachable block list outside an open insertion",
        )),
    }
}

fn block_position(node: &LoroMap, id: &ContainerID) -> Option<(LoroList, usize)> {
    let children = node_children(node)?;
    for i in 0..children.len() {
        if let Some(ValueOrContainer::Container(Container::Map(child))) = children.get(i) {
            if &child.id() == id {
                return Some((children, i));
            }
            if let Some(position) = block_position(&child, id) {
                return Some(position);
            }
        }
    }
    None
}

fn node_to_pm(node: &LoroMap) -> Result<JsonValue, CoreError> {
    export_node_to_pm_value(node, ViewProjection::Full)?
        .ok_or_else(|| invalid("block could not be exported"))
}

fn pm_attrs(node: &mut JsonValue) -> &mut JsonMap<String, JsonValue> {
    node.as_object_mut()
        .expect("validated PM node")
        .entry("attrs")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("validated PM attrs")
}

fn with_op(meta: &JsonValue, op: BlockOp) -> JsonValue {
    let mut value = meta.clone();
    value["op"] = op.as_str().into();
    value
}

fn tag_inserted_content(
    node: &mut JsonValue,
    meta: &JsonValue,
    depth: usize,
) -> Result<(), CoreError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(crate::SchemaError::ExceedsMaxDepth {
            max_depth: MAX_SCHEMA_DEPTH,
        }
        .into());
    }
    let kind = node
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| invalid("PM node missing type"))?;
    match kind {
        "text" => {
            let marks = node
                .as_object_mut()
                .expect("typed PM node")
                .entry("marks")
                .or_insert_with(|| json!([]));
            let marks = marks
                .as_array_mut()
                .ok_or_else(|| invalid("PM marks must be an array"))?;
            if marks.iter().any(|mark| {
                mark.get("type")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|kind| kind.starts_with("suggestion"))
            }) {
                return Err(invalid("cannot copy text with open suggestions"));
            }
            marks.push(json!({"type": "suggestionInsert", "attrs": meta}));
        }
        "doc" => return Err(invalid("cannot insert a document inside another document")),
        _ => {
            if node
                .get("attrs")
                .is_some_and(|attrs| !attrs.is_object() && !attrs.is_null())
            {
                return Err(invalid("PM attrs must be an object"));
            }
            if node.get("attrs").is_some_and(JsonValue::is_null) {
                node.as_object_mut().expect("typed PM node").remove("attrs");
            }
            if node
                .get("attrs")
                .and_then(|attrs| attrs.get(SUGGESTION_BLOCK_KEY))
                .is_some_and(|value| !value.is_null())
            {
                return Err(invalid("cannot copy blocks with open suggestions"));
            }
            if matches!(
                node["type"].as_str(),
                Some("hardBreak" | "image" | "footnoteReference")
            ) {
                pm_attrs(node).insert(
                    SUGGESTION_BLOCK_KEY.to_owned(),
                    with_op(meta, BlockOp::Insert),
                );
            }
            if let Some(content) = node.get_mut("content") {
                for child in content
                    .as_array_mut()
                    .ok_or_else(|| invalid("PM content must be an array"))?
                {
                    tag_inserted_content(child, meta, depth + 1)?;
                }
            }
        }
    }
    Ok(())
}

struct BlockEdit {
    list_id: ContainerID,
    range: Range<usize>,
    source_op: BlockOp,
    inserted: Vec<(JsonValue, BlockOp)>,
}

impl BlockEdit {
    fn apply(
        mut self,
        doc: &LoroDoc,
        actor: &VerifiedActor,
        sug_id: &str,
        now_ms: i64,
    ) -> Result<SuggestOpResult, CoreError> {
        validate_actor_can_suggest(actor)?;
        validate_sug_id(sug_id)?;
        validate_doc_schema(doc)?;
        if doc.is_detached() || doc_contains_suggestion_id(doc, sug_id) {
            return Err(invalid(
                "block suggestions require an attached document and an unused id",
            ));
        }

        let list = sibling_list(doc, &self.list_id)?;
        if self.range.end > list.len() {
            return Err(invalid("block edit is outside the sibling list"));
        }
        let meta = make_suggestion_meta(sug_id, actor, now_ms, None).to_json_value();
        for (block, op) in &mut self.inserted {
            if block.get("type").and_then(JsonValue::as_str) == Some("text") {
                return Err(invalid("expected a block node"));
            }
            tag_inserted_content(block, &meta, 0)?;
            pm_attrs(block).insert(SUGGESTION_BLOCK_KEY.to_owned(), with_op(&meta, *op));
        }
        let mut sources = Vec::new();
        if !self.range.is_empty() {
            let blocks = child_blocks(&list, self.range.clone())?;
            let source_group = (!self.inserted.is_empty())
                .then(|| source_group_digest(blocks.iter().map(ContainerTrait::id)));
            if let Some(group) = &source_group {
                for (node, _) in &mut self.inserted {
                    pm_attrs(node)[SUGGESTION_BLOCK_KEY]["sourceGroup"] = group.clone().into();
                }
            }
            for (i, node) in blocks.into_iter().enumerate() {
                if block_suggestion(&node).is_some() {
                    return Err(invalid("block already carries a structural suggestion"));
                }
                if has_pending_descendants(&node) {
                    return Err(invalid(PENDING_BLOCK));
                }
                let op = if self.source_op == BlockOp::Join && i == 0 {
                    BlockOp::Delete
                } else {
                    self.source_op
                };
                let mut marker = with_op(&meta, op);
                marker["sourceDigest"] = block_source_digest(&node)?.into();
                if let Some(group) = &source_group {
                    marker["sourceGroup"] = group.clone().into();
                }
                if self.source_op == BlockOp::Attr {
                    marker["previousType"] = read_node_name(&node)?.into();
                    marker["previousAttrs"] = node_attrs(&node).map_or_else(
                        || json!({}),
                        |attrs| {
                            let mut previous = attrs.get_deep_value().to_json_value();
                            previous
                                .as_object_mut()
                                .expect("attributes are a map")
                                .retain(|key, value| {
                                    key != SUGGESTION_BLOCK_KEY && !value.is_null()
                                });
                            previous
                        },
                    );
                }
                sources.push((node.id(), json_to_loro_value(&marker)));
            }
        }

        let apply = |target: &LoroDoc| -> Result<(), CoreError> {
            configure_loro_styles(target);
            for (id, marker) in &sources {
                let node = target.get_map(id.clone());
                let attrs = node_attrs(&node)
                    .ok_or_else(|| invalid("source block is missing its attributes container"))?;
                attrs.insert(SUGGESTION_BLOCK_KEY, marker.clone())?;
            }
            let list = target.get_list(self.list_id.clone());
            for (offset, (node, _)) in self.inserted.iter().enumerate() {
                insert_pm_node(&list, self.range.end + offset, node)?;
            }
            Ok(())
        };

        let scratch = doc.fork();
        apply(&scratch)?;
        validate_doc_schema(&scratch)?;
        doc.commit();
        let previous = doc.oplog_vv();
        apply(doc)?;
        doc.commit_with(CommitOptions::new().origin(SUGGEST_ORIGIN));
        Ok(SuggestOpResult {
            sug_id: sug_id.to_owned(),
            parent_id: None,
            created_new: true,
            removed_empty_suggestion: false,
            update_bytes: doc.export(ExportMode::updates(&previous))?,
        })
    }
}

/// Proposes splitting a paragraph at a Unicode offset. Inline leaves count as one position.
pub fn build_suggest_split_paragraph(
    doc: &LoroDoc,
    block_id: &ContainerID,
    offset: usize,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    split_paragraph(doc, block_id, offset, false, actor, sug_id, now_ms)
}

/// Proposes splitting a paragraph at a UTF-16 offset. Inline leaves count as one position.
pub fn build_suggest_split_paragraph_utf16(
    doc: &LoroDoc,
    block_id: &ContainerID,
    offset: usize,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    split_paragraph(doc, block_id, offset, true, actor, sug_id, now_ms)
}

fn split_paragraph(
    doc: &LoroDoc,
    block_id: &ContainerID,
    offset: usize,
    utf16: bool,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    validate_doc_schema(doc)?;
    let (list, index) = block_position(&doc.get_map(ROOT_DOC_KEY), block_id)
        .ok_or_else(|| invalid("paragraph is not reachable"))?;
    let node = &child_blocks(&list, index..index + 1)?[0];
    if read_node_name(node)? != "paragraph" {
        return Err(invalid("split requires a paragraph"));
    }
    let block = node_to_pm(node)?;
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut remaining = offset;
    for child in block
        .get("content")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        let text = child.get("text").and_then(JsonValue::as_str);
        let len = text.map_or(1, |text| {
            if utf16 {
                text.encode_utf16().count()
            } else {
                text.chars().count()
            }
        });
        if remaining == 0 {
            right.push(child.clone());
        } else if remaining >= len {
            left.push(child.clone());
            remaining -= len;
        } else if let Some(text) = text {
            let scalar = if utf16 {
                utf16_offset_to_unicode(text, remaining)?
            } else {
                remaining
            };
            let split_byte = text
                .char_indices()
                .nth(scalar)
                .expect("offset is in range")
                .0;
            let (prefix, suffix) = text.split_at(split_byte);
            let mut left_child = child.clone();
            let mut right_child = child.clone();
            left_child["text"] = prefix.into();
            right_child["text"] = suffix.into();
            left.push(left_child);
            right.push(right_child);
            remaining = 0;
        }
    }
    if remaining != 0 {
        return Err(invalid("split offset exceeds the paragraph length"));
    }
    let mut prefix = block.clone();
    prefix["content"] = left.into();
    let mut suffix = block;
    suffix["content"] = right.into();
    BlockEdit {
        list_id: list.id(),
        range: index..index + 1,
        source_op: BlockOp::Delete,
        inserted: vec![(prefix, BlockOp::Insert), (suffix, BlockOp::Split)],
    }
    .apply(doc, actor, sug_id, now_ms)
}

/// Proposes joining a text block with the next sibling. The first block supplies the resulting type.
pub fn build_suggest_join_blocks(
    doc: &LoroDoc,
    left_block_id: &ContainerID,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    validate_doc_schema(doc)?;
    let (list, index) = block_position(&doc.get_map(ROOT_DOC_KEY), left_block_id)
        .ok_or_else(|| invalid("left block is not reachable"))?;
    let range = index..index + 2;
    let blocks = child_blocks(&list, range.clone())?;
    for block in &blocks {
        if !matches!(read_node_name(block)?.as_str(), "paragraph" | "heading") {
            return Err(invalid("join requires adjacent paragraphs or headings"));
        }
    }
    let mut left = node_to_pm(&blocks[0])?;
    let right = node_to_pm(&blocks[1])?;
    let content = left
        .as_object_mut()
        .expect("exported PM node")
        .entry("content")
        .or_insert_with(|| json!([]));
    content.as_array_mut().expect("exported PM content").extend(
        right
            .get("content")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .cloned(),
    );
    BlockEdit {
        list_id: list.id(),
        range,
        source_op: BlockOp::Join,
        inserted: vec![(left, BlockOp::Insert)],
    }
    .apply(doc, actor, sug_id, now_ms)
}

/// Marks a range of whole sibling blocks for deletion.
pub fn build_suggest_delete_multiblock(
    doc: &LoroDoc,
    parent_list_id: &ContainerID,
    range: Range<usize>,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    if range.start >= range.end {
        return Err(invalid("block deletion requires a non-empty range"));
    }
    BlockEdit {
        list_id: parent_list_id.clone(),
        range,
        source_op: BlockOp::Delete,
        inserted: Vec::new(),
    }
    .apply(doc, actor, sug_id, now_ms)
}

/// Proposes inserting ProseMirror blocks at a position in a block list.
pub fn build_suggest_insert_blocks(
    doc: &LoroDoc,
    parent_list_id: &ContainerID,
    index: usize,
    blocks: &[JsonValue],
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    if blocks.is_empty() {
        return Err(invalid("provide at least one block to insert"));
    }
    BlockEdit {
        list_id: parent_list_id.clone(),
        range: index..index,
        source_op: BlockOp::Delete,
        inserted: blocks
            .iter()
            .cloned()
            .map(|block| (block, BlockOp::Insert))
            .collect(),
    }
    .apply(doc, actor, sug_id, now_ms)
}

/// Replaces a nonempty range of sibling blocks with one or more ProseMirror blocks.
#[allow(clippy::too_many_arguments)]
pub fn build_suggest_replace_blocks(
    doc: &LoroDoc,
    parent_list_id: &ContainerID,
    range: Range<usize>,
    blocks: &[JsonValue],
    is_formatting: bool,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    if range.is_empty() || blocks.is_empty() {
        return Err(invalid(
            "block replacement requires both source and replacement blocks",
        ));
    }
    BlockEdit {
        list_id: parent_list_id.clone(),
        range,
        source_op: if is_formatting {
            BlockOp::Attr
        } else {
            BlockOp::Delete
        },
        inserted: blocks
            .iter()
            .cloned()
            .map(|block| (block, BlockOp::Insert))
            .collect(),
    }
    .apply(doc, actor, sug_id, now_ms)
}

/// Proposes a heading or paragraph conversion, a list, or a blockquote around sibling blocks.
#[allow(clippy::too_many_arguments)]
pub fn build_suggest_block_attr(
    doc: &LoroDoc,
    parent_list_id: &ContainerID,
    range: Range<usize>,
    target_type: &str,
    attrs: &JsonMap<String, JsonValue>,
    actor: &VerifiedActor,
    sug_id: &str,
    now_ms: i64,
) -> Result<SuggestOpResult, CoreError> {
    validate_doc_schema(doc)?;
    let list = sibling_list(doc, parent_list_id)?;
    let blocks = child_blocks(&list, range.clone())?
        .iter()
        .map(node_to_pm)
        .collect::<Result<Vec<_>, _>>()?;
    let converted = match target_type {
        "paragraph" | "heading" => blocks
            .into_iter()
            .map(|mut block| {
                if !matches!(block["type"].as_str(), Some("paragraph" | "heading")) {
                    return Err(invalid(
                        "heading or paragraph conversion requires text blocks",
                    ));
                }
                if block
                    .get("attrs")
                    .and_then(|attrs| attrs.get(SUGGESTION_BLOCK_KEY))
                    .is_some_and(|value| !value.is_null())
                {
                    return Err(invalid("block already carries a structural suggestion"));
                }
                block["type"] = target_type.into();
                block["attrs"] = JsonValue::Object(attrs.clone());
                Ok(block)
            })
            .collect::<Result<Vec<_>, _>>()?,
        "blockquote" => vec![json!({"type": target_type, "attrs": attrs, "content": blocks})],
        "bulletList" | "orderedList" | "taskList" => {
            let item_type = if target_type == "taskList" {
                "taskItem"
            } else {
                "listItem"
            };
            let items: Vec<_> = blocks
                .into_iter()
                .map(|block| json!({"type": item_type, "content": [block]}))
                .collect();
            vec![json!({"type": target_type, "attrs": attrs, "content": items})]
        }
        _ => return Err(invalid("unsupported block conversion target")),
    };
    BlockEdit {
        list_id: list.id(),
        range,
        source_op: BlockOp::Attr,
        inserted: converted
            .into_iter()
            .map(|block| (block, BlockOp::Insert))
            .collect(),
    }
    .apply(doc, actor, sug_id, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        import_prosemirror_json, project_markdown, validate_suggest_update, MarkdownExportMode,
        Role,
    };

    #[test]
    fn cross_block_replacement_round_trips_through_suggest_validation() {
        let paragraph = |text: &str| {
            json!({
                "type": "paragraph", "content": [{"type": "text", "text": text}]
            })
        };
        let before = LoroDoc::new();
        let pm = json!({"type": "doc", "content": [
            paragraph("Alpha bravo."),
            paragraph("Charlie delta."),
            paragraph("Echo foxtrot."),
        ]});
        import_prosemirror_json(&before, &serde_json::to_vec(&pm).unwrap()).unwrap();
        let after = before.fork();
        let list = node_children(&after.get_map(ROOT_DOC_KEY)).unwrap();
        let actor = VerifiedActor {
            actor_key: "user:bob".to_owned(),
            display_name: "Bob".to_owned(),
            role: Role::Suggest,
        };
        build_suggest_replace_blocks(
            &after,
            &list.id(),
            0..2,
            &[paragraph("Alpha new one"), paragraph("new two delta.")],
            false,
            &actor,
            "replacement",
            1,
        )
        .unwrap();
        let update = after
            .export(ExportMode::updates(&before.oplog_vv()))
            .unwrap();
        let validated =
            validate_suggest_update(&before, &mut None, &update, &actor, 1_000_000).unwrap();
        assert_eq!(validated.touched_suggestion_ids, ["replacement"]);
        before.import(&update).unwrap();
        let baseline = project_markdown(&before, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(baseline, "Alpha bravo.\n\nCharlie delta.\n\nEcho foxtrot.");
        crate::accept_suggestion(&before, "replacement").unwrap();
        let accepted = project_markdown(&before, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(accepted, "Alpha new one\n\nnew two delta.\n\nEcho foxtrot.");
    }
}
