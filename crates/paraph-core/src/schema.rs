use std::collections::{BTreeMap, BTreeSet};

use loro::{
    CommitOptions, Container, ContainerID, ContainerTrait, ExpandType, LoroDoc, LoroList, LoroMap,
    LoroText, LoroValue, StyleConfig, StyleConfigMap, ToJson, ValueOrContainer,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map as JsonMap, Value as JsonValue};

use crate::error::{CoreError, SchemaError};

pub const ROOT_DOC_KEY: &str = "doc";
pub const NODE_NAME_KEY: &str = "nodeName";
pub const ATTRIBUTES_KEY: &str = "attributes";
pub const CHILDREN_KEY: &str = "children";
pub(crate) const SUGGESTION_BLOCK_KEY: &str = "suggestionBlock";

pub const MAX_SCHEMA_DEPTH: usize = 32;

const ALLOWED_BLOCK_OR_INLINE_NODES: &[&str] = &[
    "doc",
    "paragraph",
    "heading",
    "blockquote",
    "bulletList",
    "orderedList",
    "listItem",
    "taskList",
    "taskItem",
    "codeBlock",
    "table",
    "tableRow",
    "tableHeader",
    "tableCell",
    "horizontalRule",
    "hardBreak",
    "image",
    "footnoteReference",
    "footnoteDefinition",
];

pub(crate) const ALLOWED_CONTENT_MARKS: &[&str] = &["bold", "italic", "strike", "code", "link"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    View,
    Comment,
    Suggest,
    Edit,
    Owner,
}

impl Role {
    pub fn can_edit(self) -> bool {
        matches!(self, Self::Edit | Self::Owner)
    }

    pub fn can_suggest(self) -> bool {
        matches!(self, Self::Suggest | Self::Edit | Self::Owner)
    }

    pub fn can_comment(self) -> bool {
        matches!(
            self,
            Self::Comment | Self::Suggest | Self::Edit | Self::Owner
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedActor {
    pub actor_key: String,
    pub display_name: String,
    pub role: Role,
}

/// The account that owns suggestion marks, including marks written by its tokens.
pub(crate) fn owner_actor_key(key: &str) -> &str {
    match key.split_once("/token:") {
        Some((owner, _)) if owner.starts_with("user:") => owner,
        _ => key,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ViewProjection {
    Full,
    AcceptedBaseline,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocSummary {
    pub block_count: usize,
    pub char_count: usize,
    pub word_count: usize,
    pub heading_count: usize,
    pub task_count: usize,
    pub checked_task_count: usize,
    pub code_block_count: usize,
    pub table_count: usize,
    pub open_suggestion_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockOp {
    Insert,
    Delete,
    Split,
    Join,
    Attr,
}

impl BlockOp {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Delete => "delete",
            Self::Split => "split",
            Self::Join => "join",
            Self::Attr => "attr",
        }
    }

    pub(crate) fn is_insertion(self) -> bool {
        matches!(self, Self::Insert | Self::Split)
    }
}

pub(crate) fn block_op(value: &LoroValue) -> Option<BlockOp> {
    let LoroValue::Map(fields) = value else {
        return None;
    };
    match fields.get("op")? {
        LoroValue::String(op) => match op.as_str() {
            "insert" => Some(BlockOp::Insert),
            "delete" => Some(BlockOp::Delete),
            "split" => Some(BlockOp::Split),
            "join" => Some(BlockOp::Join),
            "attr" => Some(BlockOp::Attr),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn node_attrs(node: &LoroMap) -> Option<LoroMap> {
    match node.get(ATTRIBUTES_KEY) {
        Some(ValueOrContainer::Container(Container::Map(attrs))) => Some(attrs),
        _ => None,
    }
}

pub(crate) fn node_children(node: &LoroMap) -> Option<LoroList> {
    match node.get(CHILDREN_KEY) {
        Some(ValueOrContainer::Container(Container::List(children))) => Some(children),
        _ => None,
    }
}

pub(crate) fn block_suggestion(node: &LoroMap) -> Option<LoroValue> {
    match node_attrs(node)?.get(SUGGESTION_BLOCK_KEY)? {
        ValueOrContainer::Value(value @ LoroValue::Map(_)) => Some(value),
        _ => None,
    }
}

pub(crate) struct BlockReplacement {
    pub(crate) node_id: ContainerID,
    pub(crate) source_group: String,
}

pub(crate) fn source_group_digest(ids: impl IntoIterator<Item = ContainerID>) -> String {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    for id in ids {
        let id = id.to_string();
        hash.update((id.len() as u64).to_be_bytes());
        hash.update(id);
    }
    format!("{:x}", hash.finalize())
}

#[derive(Default)]
pub(crate) struct BlockGroups {
    pub(crate) sources: BTreeMap<usize, BlockReplacement>,
    pub(crate) replacements: BTreeMap<usize, String>,
}

pub(crate) fn block_groups(siblings: &LoroList) -> BlockGroups {
    use crate::suggest::extract_str_field;

    let mut groups = BlockGroups::default();
    let mut sources: Vec<(usize, ContainerID)> = Vec::new();
    let mut group_id = String::new();
    let mut active_group = None;
    for i in 0..siblings.len() {
        let marker = match siblings.get(i) {
            Some(ValueOrContainer::Container(Container::Map(node))) => {
                block_suggestion(&node).map(|meta| (node.id(), meta))
            }
            _ => None,
        };
        let Some((node_id, meta)) = marker else {
            sources.clear();
            active_group = None;
            continue;
        };
        let id = extract_str_field(&meta, "id").unwrap_or_default();
        if group_id != id {
            sources.clear();
            active_group = None;
            id.clone_into(&mut group_id);
        }
        if block_op(&meta).is_some_and(BlockOp::is_insertion) {
            if !sources.is_empty() {
                let source_group = source_group_digest(sources.iter().map(|(_, id)| id.clone()));
                for (source, _) in sources.drain(..) {
                    groups.sources.insert(
                        source,
                        BlockReplacement {
                            node_id: node_id.clone(),
                            source_group: source_group.clone(),
                        },
                    );
                }
                active_group = Some(source_group);
            }
            if let Some(group) = &active_group {
                groups.replacements.insert(i, group.clone());
            }
        } else {
            active_group = None;
            sources.push((i, node_id));
        }
    }
    groups
}

pub(crate) fn block_source_digest(node: &LoroMap) -> Result<String, CoreError> {
    use sha2::{Digest, Sha256};

    let mut source = export_node_to_pm_value(node, ViewProjection::Full)?
        .ok_or_else(|| CoreError::InvalidInput("cannot snapshot replacement source".into()))?;
    if let Some(attrs) = source.get_mut("attrs").and_then(JsonValue::as_object_mut) {
        attrs.remove(SUGGESTION_BLOCK_KEY);
        if attrs.is_empty() {
            source
                .as_object_mut()
                .expect("projected node is an object")
                .remove("attrs");
        }
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&source)?)
    ))
}

pub(crate) fn previous_block_state(
    value: &LoroValue,
) -> (Option<&str>, Option<&loro::LoroMapValue>) {
    let LoroValue::Map(fields) = value else {
        return (None, None);
    };
    let previous_type = match fields
        .get("previousType")
        .or_else(|| fields.get("prevNodeName"))
    {
        Some(LoroValue::String(name)) => Some(name.as_str()),
        _ => None,
    };
    let previous_attrs = match fields
        .get("previousAttrs")
        .or_else(|| fields.get("prevAttrs"))
    {
        Some(LoroValue::Map(attrs)) => Some(attrs),
        _ => None,
    };
    (previous_type, previous_attrs)
}

fn validate_block_suggestion(node_name: &str, value: &ValueOrContainer) -> Result<(), SchemaError> {
    if matches!(value, ValueOrContainer::Value(LoroValue::Null)) {
        return Ok(());
    }
    let invalid = |reason: &str| SchemaError::InvalidContainerChild {
        parent: node_name.to_owned(),
        reason: format!("invalid suggestionBlock: {reason}"),
    };
    let ValueOrContainer::Value(value @ LoroValue::Map(fields)) = value else {
        return Err(invalid("expected a metadata map"));
    };
    if node_name == "doc" {
        return Err(invalid("root cannot carry a block suggestion"));
    }
    let op = block_op(value).ok_or_else(|| invalid("unknown operation"))?;
    if !matches!(fields.get("id"), Some(LoroValue::String(id)) if !id.is_empty() && !id.contains(':'))
    {
        return Err(invalid("expected a non-empty id without colons"));
    }
    if !matches!(fields.get("authorId"), Some(LoroValue::String(id)) if !id.is_empty())
        || !matches!(fields.get("authorName"), Some(LoroValue::String(_)))
    {
        return Err(invalid("expected authorId and authorName"));
    }
    // Older snapshots and ProseMirror imports omitted timestamps.
    match fields.get("createdAt") {
        None | Some(LoroValue::I64(_)) => {}
        Some(LoroValue::Double(time)) if time.is_finite() => {}
        _ => return Err(invalid("expected a numeric createdAt")),
    }
    match fields.get("parentId") {
        None | Some(LoroValue::Null) => {}
        Some(LoroValue::String(id))
            if !id.is_empty()
                && !id.contains(':')
                && fields.get("id") != fields.get("parentId") => {}
        _ => return Err(invalid("expected a distinct parentId or null")),
    }
    for key in ["previousType", "prevNodeName"] {
        match fields.get(key) {
            None => {}
            Some(LoroValue::String(name))
                if op == BlockOp::Attr
                    && name.as_str() != "doc"
                    && ALLOWED_BLOCK_OR_INLINE_NODES.contains(&name.as_str()) => {}
            _ => return Err(invalid("invalid previousType")),
        }
    }
    for key in ["previousAttrs", "prevAttrs"] {
        match fields.get(key) {
            None => {}
            Some(LoroValue::Map(attrs))
                if op == BlockOp::Attr && !attrs.contains_key(SUGGESTION_BLOCK_KEY) => {}
            _ => return Err(invalid("invalid previousAttrs")),
        }
    }
    let (previous_type, previous_attrs) = previous_block_state(value);
    if previous_type.unwrap_or(node_name) == "heading" {
        match previous_attrs.and_then(|attrs| attrs.get("level")) {
            None | Some(LoroValue::I64(1..=6)) => {}
            Some(LoroValue::Double(level))
                if level.fract() == 0.0 && (1.0..=6.0).contains(level) => {}
            _ => return Err(invalid("invalid previous heading level")),
        }
    }
    if previous_type.unwrap_or(node_name) == "image" {
        if let Some(attrs) = previous_attrs {
            if !matches!(attrs.get("src"), Some(LoroValue::String(src)) if is_safe_image_src(src.as_str()))
            {
                return Err(invalid("invalid previous image source"));
            }
            if attrs
                .get("href")
                .is_some_and(|href| !valid_image_link(href))
            {
                return Err(invalid("invalid previous image link"));
            }
        }
    }
    Ok(())
}

/// Configures Peritext style expand rules identically on server and WASM:
/// - `bold`, `italic`, `strike` -> `ExpandType::After`
/// - `code`, `link` -> `ExpandType::None`
/// - default fallback (covering all `suggestion*:<id>` dynamic keys) -> `ExpandType::None`
pub fn configure_loro_styles(doc: &LoroDoc) {
    let mut styles = StyleConfigMap::new();
    styles.insert(
        "bold".into(),
        StyleConfig {
            expand: ExpandType::After,
        },
    );
    styles.insert(
        "italic".into(),
        StyleConfig {
            expand: ExpandType::After,
        },
    );
    styles.insert(
        "strike".into(),
        StyleConfig {
            expand: ExpandType::After,
        },
    );
    styles.insert(
        "code".into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    styles.insert(
        "link".into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    styles.insert(
        "suggestionInsert".into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    styles.insert(
        "suggestionDelete".into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    styles.insert(
        "suggestionFormat".into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    doc.config_text_style(styles);
    doc.config_default_text_style(Some(StyleConfig {
        expand: ExpandType::None,
    }));
}

fn get_or_insert_map(map: &LoroMap, key: &str) -> Result<LoroMap, CoreError> {
    if let Some(ValueOrContainer::Container(Container::Map(existing))) = map.get(key) {
        return Ok(existing);
    }
    Ok(map.insert_container(key, LoroMap::new())?)
}

pub(crate) fn get_or_insert_list(map: &LoroMap, key: &str) -> Result<LoroList, CoreError> {
    if let Some(ValueOrContainer::Container(Container::List(existing))) = map.get(key) {
        return Ok(existing);
    }
    Ok(map.insert_container(key, LoroList::new())?)
}

/// Initializes an empty canonical document (`doc -> paragraph -> LoroText("")`) if uninitialized.
pub fn init_empty_doc(doc: &LoroDoc) -> Result<(), CoreError> {
    configure_loro_styles(doc);
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.get(NODE_NAME_KEY).is_some() {
        return Ok(());
    }

    root.insert(NODE_NAME_KEY, "doc")?;
    let _attrs = get_or_insert_map(&root, ATTRIBUTES_KEY)?;
    let children = get_or_insert_list(&root, CHILDREN_KEY)?;

    let para = children.push_container(LoroMap::new())?;
    para.insert(NODE_NAME_KEY, "paragraph")?;
    let _para_attrs = get_or_insert_map(&para, ATTRIBUTES_KEY)?;
    let para_children = get_or_insert_list(&para, CHILDREN_KEY)?;
    let _text = para_children.push_container(LoroText::new())?;

    doc.commit_with(CommitOptions::new().origin("sys:init"));
    Ok(())
}

/// Validates that a `LoroDoc` strictly conforms to Paraph's GFM-isomorphic ProseMirror container schema.
pub fn validate_doc_schema(doc: &LoroDoc) -> Result<(), SchemaError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    if root.is_empty() {
        return Err(SchemaError::MissingRootDoc);
    }

    let root_name = read_node_name(&root)?;
    if root_name != "doc" {
        return Err(SchemaError::InvalidContainerChild {
            parent: ROOT_DOC_KEY.to_owned(),
            reason: format!("root nodeName must be 'doc', got '{root_name}'"),
        });
    }

    validate_node_map(&root, 0)
}

pub(crate) fn read_node_name(map: &LoroMap) -> Result<String, SchemaError> {
    match map.get(NODE_NAME_KEY) {
        Some(ValueOrContainer::Value(LoroValue::String(s))) => Ok(s.to_string()),
        _ => Err(SchemaError::MissingNodeName),
    }
}

fn validate_node_map(map: &LoroMap, depth: usize) -> Result<(), SchemaError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SchemaError::ExceedsMaxDepth {
            max_depth: MAX_SCHEMA_DEPTH,
        });
    }

    let node_name = read_node_name(map)?;
    if !ALLOWED_BLOCK_OR_INLINE_NODES.contains(&node_name.as_str()) {
        return Err(SchemaError::UnknownNodeName(node_name));
    }

    let attrs_map_opt = match map.get(ATTRIBUTES_KEY) {
        None => None,
        Some(ValueOrContainer::Container(Container::Map(attrs_map))) => Some(attrs_map),
        Some(_) => {
            return Err(SchemaError::InvalidContainerChild {
                parent: node_name,
                reason: "'attributes' must be a LoroMap".to_owned(),
            });
        }
    };

    if let Some(value) = attrs_map_opt
        .as_ref()
        .and_then(|attrs| attrs.get(SUGGESTION_BLOCK_KEY))
    {
        validate_block_suggestion(&node_name, &value)?;
    }

    if node_name == "heading" {
        if let Some(attrs_map) = &attrs_map_opt {
            if let Some(ValueOrContainer::Value(val)) = attrs_map.get("level") {
                match val {
                    LoroValue::I64(lvl) if (1..=6).contains(&lvl) => {}
                    LoroValue::I64(lvl) => {
                        return Err(SchemaError::InvalidHeadingLevel(lvl));
                    }
                    LoroValue::Double(f) if f.fract() == 0.0 && (1.0..=6.0).contains(&f) => {}
                    _ => {
                        return Err(SchemaError::InvalidHeadingLevel(-1));
                    }
                }
            }
        }
    } else if node_name == "taskList" {
        match attrs_map_opt.as_ref().and_then(|m| m.get("start")) {
            None | Some(ValueOrContainer::Value(LoroValue::Null | LoroValue::I64(0..))) => {}
            Some(ValueOrContainer::Value(LoroValue::Double(n))) if n >= 0.0 && n.fract() == 0.0 => {
            }
            _ => {
                return Err(SchemaError::InvalidContainerChild {
                    parent: node_name,
                    reason: "expected a nonnegative list start".into(),
                })
            }
        }
    } else if matches!(
        node_name.as_str(),
        "footnoteReference" | "footnoteDefinition"
    ) {
        if !matches!(attrs_map_opt.as_ref().and_then(|m| m.get("label")),
            Some(ValueOrContainer::Value(LoroValue::String(label))) if !label.trim().is_empty() && !label.contains(['\n', '\r']))
        {
            return Err(SchemaError::InvalidContainerChild {
                parent: node_name,
                reason: "expected a single-line footnote label".into(),
            });
        }
    } else if node_name == "image" {
        if let Some(href) = attrs_map_opt.as_ref().and_then(|m| m.get("href")) {
            if !matches!(href, ValueOrContainer::Value(ref value) if valid_image_link(value)) {
                return Err(SchemaError::UnsafeLinkHref("invalid image link".into()));
            }
        }
        let src_val = attrs_map_opt.as_ref().and_then(|m| m.get("src"));
        match src_val {
            Some(ValueOrContainer::Value(LoroValue::String(src)))
                if is_safe_image_src(src.as_str()) => {}
            Some(ValueOrContainer::Value(LoroValue::String(src))) => {
                return Err(SchemaError::UnsafeImageSrc(src.to_string()));
            }
            _ => {
                return Err(SchemaError::UnsafeImageSrc(
                    "<missing or non-string image src>".to_owned(),
                ));
            }
        }
    }

    let children_opt = match map.get(CHILDREN_KEY) {
        None => None,
        Some(ValueOrContainer::Container(Container::List(list))) => Some(list),
        Some(_) => {
            return Err(SchemaError::InvalidContainerChild {
                parent: node_name,
                reason: "'children' must be a LoroList".to_owned(),
            });
        }
    };

    let is_leaf = matches!(
        node_name.as_str(),
        "horizontalRule" | "hardBreak" | "image" | "footnoteReference"
    );
    if is_leaf {
        if let Some(list) = children_opt {
            if !list.is_empty() {
                return Err(SchemaError::InvalidContainerChild {
                    parent: node_name,
                    reason: "leaf node cannot have children".to_owned(),
                });
            }
        }
        return Ok(());
    }

    let Some(children) = children_opt else {
        if node_name == "doc" {
            return Err(SchemaError::InvalidContainerChild {
                parent: node_name,
                reason: "'doc' requires at least one block child".to_owned(),
            });
        }
        return Ok(());
    };

    if node_name == "doc" && children.is_empty() {
        return Err(SchemaError::InvalidContainerChild {
            parent: node_name,
            reason: "'doc' must contain at least one block".to_owned(),
        });
    }

    let is_textblock = matches!(node_name.as_str(), "paragraph" | "heading" | "codeBlock");

    for idx in 0..children.len() {
        let Some(child) = children.get(idx) else {
            continue;
        };
        match child {
            ValueOrContainer::Container(Container::Text(text)) => {
                if !is_textblock {
                    return Err(SchemaError::InvalidContainerChild {
                        parent: node_name,
                        reason: "LoroText is only allowed inside textblocks".to_owned(),
                    });
                }
                validate_loro_text(&text, node_name == "codeBlock")?;
            }
            ValueOrContainer::Container(Container::Map(child_map)) => {
                let child_name = read_node_name(&child_map)?;
                if !ALLOWED_BLOCK_OR_INLINE_NODES.contains(&child_name.as_str()) {
                    return Err(SchemaError::UnknownNodeName(child_name));
                }
                validate_parent_child_pair(&node_name, &child_name)?;
                validate_node_map(&child_map, depth + 1)?;
            }
            _ => {
                return Err(SchemaError::InvalidContainerChild {
                    parent: node_name,
                    reason: "children list elements must be LoroMap or LoroText".to_owned(),
                });
            }
        }
    }

    Ok(())
}

fn validate_parent_child_pair(parent: &str, child: &str) -> Result<(), SchemaError> {
    let valid = match parent {
        "doc" | "blockquote" | "footnoteDefinition" | "listItem" | "taskItem" | "tableHeader"
        | "tableCell" => matches!(
            child,
            "paragraph"
                | "heading"
                | "blockquote"
                | "footnoteDefinition"
                | "bulletList"
                | "orderedList"
                | "taskList"
                | "codeBlock"
                | "table"
                | "horizontalRule"
        ),
        "bulletList" | "orderedList" => child == "listItem",
        "taskList" => child == "taskItem",
        "table" => child == "tableRow",
        "tableRow" => matches!(child, "tableHeader" | "tableCell"),
        "paragraph" | "heading" => matches!(child, "hardBreak" | "image" | "footnoteReference"),
        "codeBlock" => false,
        _ => false,
    };

    if !valid {
        return Err(SchemaError::InvalidContainerChild {
            parent: parent.to_owned(),
            reason: format!("child node '{child}' is not allowed inside '{parent}'"),
        });
    }
    Ok(())
}

fn validate_loro_text(text: &LoroText, is_code_block: bool) -> Result<(), SchemaError> {
    let richtext = text.get_richtext_value();
    let LoroValue::List(runs) = richtext else {
        return Ok(());
    };

    for run in runs.iter() {
        let LoroValue::Map(run_map) = run else {
            continue;
        };
        let Some(LoroValue::Map(attrs_map)) = run_map.get("attributes") else {
            continue;
        };
        for (key, val) in attrs_map.iter() {
            if matches!(val, LoroValue::Null | LoroValue::Bool(false)) {
                continue;
            }
            if is_code_block && !key.starts_with("suggestion") {
                return Err(SchemaError::InvalidMarkKey(format!(
                    "content mark '{key}' is not permitted inside codeBlock"
                )));
            }
            validate_mark_key_and_value(key, val)?;
        }
    }

    Ok(())
}

fn validate_mark_key_and_value(key: &str, val: &LoroValue) -> Result<(), SchemaError> {
    if ALLOWED_CONTENT_MARKS.contains(&key) {
        if key == "link" {
            let LoroValue::Map(link_attrs) = val else {
                return Err(SchemaError::UnsafeLinkHref(
                    "<link mark value must be a map>".to_owned(),
                ));
            };
            match link_attrs.get("href") {
                Some(LoroValue::String(href)) if is_safe_link_href(href.as_str()) => {}
                Some(LoroValue::String(href)) => {
                    return Err(SchemaError::UnsafeLinkHref(href.to_string()));
                }
                _ => {
                    return Err(SchemaError::UnsafeLinkHref(
                        "<link mark missing string href>".to_owned(),
                    ));
                }
            }
        }
        return Ok(());
    }

    if let Some(sug_id) = key.strip_prefix("suggestionInsert:") {
        if !sug_id.is_empty() {
            return Ok(());
        }
    } else if let Some(sug_id) = key.strip_prefix("suggestionDelete:") {
        if !sug_id.is_empty() {
            return Ok(());
        }
    } else if let Some(rest) = key.strip_prefix("suggestionFormat:") {
        if let Some((sug_id, target_mark)) = rest.split_once(':') {
            if !sug_id.is_empty() && ALLOWED_CONTENT_MARKS.contains(&target_mark) {
                return Ok(());
            }
        }
    }

    Err(SchemaError::InvalidMarkKey(key.to_owned()))
}

// Storage policy only. The editor must never use this as permission to navigate or fetch.
fn inert_destination(url: &str) -> bool {
    if url.contains('\\') || url.chars().any(char::is_control) {
        return false;
    }
    let first = url.split(['/', '?', '#']).next().unwrap_or_default();
    let Some((scheme, _)) = first.split_once(':') else {
        return true;
    };
    !scheme.is_empty()
        && scheme
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
        && !matches!(
            scheme.to_ascii_lowercase().as_str(),
            "javascript"
                | "data"
                | "vbscript"
                | "file"
                | "blob"
                | "filesystem"
                | "about"
                | "view-source"
                | "jar"
                | "intent"
        )
}

pub fn is_safe_link_href(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("//")
        || trimmed.starts_with("/\\")
        || trimmed.starts_with("\\/")
        || trimmed.starts_with("\\\\")
    {
        return false;
    }
    if trimmed.starts_with('#') || trimmed.starts_with('/') || trimmed.starts_with("./") {
        // Reject backslashes in relative paths because browsers normalize `\` to `/`.
        return !trimmed.contains('\\');
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || inert_destination(trimmed)
}

fn valid_image_link(value: &LoroValue) -> bool {
    matches!(value, LoroValue::Null)
        || matches!(value, LoroValue::String(url) if is_safe_link_href(url.as_str()))
}

pub fn is_safe_image_src(src: &str) -> bool {
    let trimmed = src.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/\\")
        || trimmed.starts_with("\\/")
        || trimmed.starts_with("\\\\")
    {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix("/api/v1/attachments/") {
        return !rest.is_empty() && !rest.contains('\\');
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || inert_destination(trimmed)
}

/// Exports the canonical `LoroDoc` container tree as ProseMirror JSON (`Full` or `AcceptedBaseline`).
pub fn export_prosemirror_json(doc: &LoroDoc, mode: ViewProjection) -> Result<Vec<u8>, CoreError> {
    validate_doc_schema(doc)?;
    let root = doc.get_map(ROOT_DOC_KEY);
    let Some(pm_doc) = export_node_to_pm_value(&root, mode)? else {
        return Err(CoreError::InvalidInput(
            "root document resolved to empty".to_owned(),
        ));
    };
    Ok(serde_json::to_vec(&pm_doc)?)
}

pub(crate) fn export_node_to_pm_value(
    map: &LoroMap,
    mode: ViewProjection,
) -> Result<Option<JsonValue>, CoreError> {
    export_projected_node(map, mode, false)
}

fn export_projected_node(
    map: &LoroMap,
    mode: ViewProjection,
    has_replacement: bool,
) -> Result<Option<JsonValue>, CoreError> {
    let mut node_name = read_node_name(map)?;
    let mut attrs_json = node_attrs(map)
        .map(|attrs| val_to_json_obj(&attrs.get_deep_value()))
        .unwrap_or_default();
    if mode == ViewProjection::AcceptedBaseline {
        attrs_json.remove(SUGGESTION_BLOCK_KEY);
        if let Some(suggestion) = block_suggestion(map) {
            match block_op(&suggestion) {
                Some(op) if op.is_insertion() => return Ok(None),
                Some(BlockOp::Attr)
                    if !has_replacement
                        && crate::suggest::extract_str_field(&suggestion, "sourceGroup")
                            .is_none() =>
                {
                    let (previous_type, previous_attrs) = previous_block_state(&suggestion);
                    if let Some(previous_type) = previous_type {
                        node_name = previous_type.to_owned();
                    }
                    if let Some(previous_attrs) = previous_attrs {
                        attrs_json = val_to_json_obj(&LoroValue::Map(previous_attrs.clone()));
                    }
                }
                _ => {}
            }
        }
    }

    let mut content_arr = Vec::new();
    if let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) {
        let replacements = if mode == ViewProjection::AcceptedBaseline {
            block_groups(&children).sources
        } else {
            BTreeMap::new()
        };
        for idx in 0..children.len() {
            let Some(child) = children.get(idx) else {
                continue;
            };
            match child {
                ValueOrContainer::Container(Container::Map(child_map)) => {
                    if let Some(child_val) =
                        export_projected_node(&child_map, mode, replacements.contains_key(&idx))?
                    {
                        content_arr.push(child_val);
                    }
                }
                ValueOrContainer::Container(Container::Text(text)) => {
                    export_text_runs(&text, mode, &mut content_arr);
                }
                _ => {}
            }
        }
    }

    if node_name == "doc" && content_arr.is_empty() {
        content_arr.push(json!({ "type": "paragraph" }));
    }

    let mut out = JsonMap::new();
    out.insert("type".to_owned(), JsonValue::String(node_name));
    if !attrs_json.is_empty() {
        out.insert("attrs".to_owned(), JsonValue::Object(attrs_json));
    }
    if !content_arr.is_empty() {
        out.insert("content".to_owned(), JsonValue::Array(content_arr));
    }
    Ok(Some(JsonValue::Object(out)))
}

fn export_text_runs(text: &LoroText, mode: ViewProjection, out: &mut Vec<JsonValue>) {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        return;
    };

    for run in runs.iter() {
        let LoroValue::Map(run_map) = run else {
            continue;
        };
        let Some(LoroValue::String(text_str)) = run_map.get("insert") else {
            continue;
        };
        if text_str.is_empty() {
            continue;
        }

        let mut has_sug_insert = false;
        let mut marks_map: BTreeMap<String, JsonValue> = BTreeMap::new();

        if let Some(LoroValue::Map(attrs_map)) = run_map.get("attributes") {
            for (key, val) in attrs_map.iter() {
                if matches!(val, LoroValue::Null | LoroValue::Bool(false)) {
                    continue;
                }
                if key.starts_with("suggestionInsert:") {
                    has_sug_insert = true;
                    if mode == ViewProjection::Full {
                        let sug_id = key.trim_start_matches("suggestionInsert:");
                        let mut m_attrs = val_to_json_obj(val);
                        m_attrs
                            .entry("id".to_owned())
                            .or_insert_with(|| JsonValue::String(sug_id.to_owned()));
                        marks_map.insert(
                            key.clone(),
                            json!({ "type": "suggestionInsert", "attrs": m_attrs }),
                        );
                    }
                } else if key.starts_with("suggestionDelete:") {
                    if mode == ViewProjection::Full {
                        let sug_id = key.trim_start_matches("suggestionDelete:");
                        let mut m_attrs = val_to_json_obj(val);
                        m_attrs
                            .entry("id".to_owned())
                            .or_insert_with(|| JsonValue::String(sug_id.to_owned()));
                        marks_map.insert(
                            key.clone(),
                            json!({ "type": "suggestionDelete", "attrs": m_attrs }),
                        );
                    }
                } else if let Some(rest) = key.strip_prefix("suggestionFormat:") {
                    if mode == ViewProjection::Full {
                        if let Some((sug_id, mark_type)) = rest.split_once(':') {
                            let mut m_attrs = val_to_json_obj(val);
                            m_attrs
                                .entry("id".to_owned())
                                .or_insert_with(|| JsonValue::String(sug_id.to_owned()));
                            m_attrs
                                .entry("markType".to_owned())
                                .or_insert_with(|| JsonValue::String(mark_type.to_owned()));
                            marks_map.insert(
                                key.clone(),
                                json!({ "type": "suggestionFormat", "attrs": m_attrs }),
                            );
                        }
                    }
                } else {
                    let m_attrs = val_to_json_obj(val);
                    if m_attrs.is_empty() {
                        marks_map.insert(key.clone(), json!({ "type": key }));
                    } else {
                        marks_map.insert(key.clone(), json!({ "type": key, "attrs": m_attrs }));
                    }
                }
            }
        }

        if mode == ViewProjection::AcceptedBaseline && has_sug_insert {
            continue;
        }

        let marks_vec: Vec<JsonValue> = marks_map.into_values().collect();
        let mut node_obj = JsonMap::new();
        node_obj.insert("type".to_owned(), JsonValue::String("text".to_owned()));
        node_obj.insert("text".to_owned(), JsonValue::String(text_str.to_string()));
        if !marks_vec.is_empty() {
            node_obj.insert("marks".to_owned(), JsonValue::Array(marks_vec));
        }
        out.push(JsonValue::Object(node_obj));
    }
}

fn val_to_json_obj(val: &LoroValue) -> JsonMap<String, JsonValue> {
    match val.to_json_value() {
        JsonValue::Object(map) => map,
        _ => JsonMap::new(),
    }
}

/// Imports a ProseMirror JSON document into `doc`, replacing its root `"doc"` container contents.
pub fn import_prosemirror_json(doc: &LoroDoc, pm_json: &[u8]) -> Result<(), CoreError> {
    configure_loro_styles(doc);
    let parsed: JsonValue = serde_json::from_slice(pm_json)?;
    let Some(node_type) = parsed.get("type").and_then(JsonValue::as_str) else {
        return Err(CoreError::InvalidInput(
            "ProseMirror JSON root missing 'type'".to_owned(),
        ));
    };
    if node_type != "doc" {
        return Err(CoreError::InvalidInput(format!(
            "expected root type 'doc', got '{node_type}'"
        )));
    }

    let root = doc.get_map(ROOT_DOC_KEY);
    root.insert(NODE_NAME_KEY, "doc")?;
    let attrs = get_or_insert_map(&root, ATTRIBUTES_KEY)?;
    clear_loro_map(&attrs)?;
    let children = get_or_insert_list(&root, CHILDREN_KEY)?;
    if !children.is_empty() {
        children.delete(0, children.len())?;
    }

    populate_children_from_pm(&children, parsed.get("content"))?;
    validate_doc_schema(doc)?;
    doc.commit_with(CommitOptions::new().origin("sys:import"));
    Ok(())
}

pub(crate) fn clear_loro_map(map: &LoroMap) -> Result<(), CoreError> {
    let mut keys = Vec::new();
    map.for_each(|k, _| keys.push(k.to_owned()));
    for k in keys {
        map.delete(&k)?;
    }
    Ok(())
}

pub(crate) fn populate_children_from_pm(
    parent_list: &LoroList,
    content_val: Option<&JsonValue>,
) -> Result<(), CoreError> {
    let Some(JsonValue::Array(items)) = content_val else {
        return Ok(());
    };

    let mut idx = 0;
    while idx < items.len() {
        let item = &items[idx];
        let item_type = item
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| CoreError::InvalidInput("PM node missing 'type'".to_owned()))?;

        if item_type == "text" {
            let text_container = parent_list.push_container(LoroText::new())?;
            let mut char_pos: usize = 0;
            let mut pending_marks: Vec<(std::ops::Range<usize>, String, LoroValue)> = Vec::new();
            while idx < items.len()
                && items[idx].get("type").and_then(JsonValue::as_str) == Some("text")
            {
                let text_item = &items[idx];
                let s = text_item
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let char_len = s.chars().count();
                if char_len > 0 {
                    text_container.insert(char_pos, s)?;
                    if let Some(JsonValue::Array(marks)) = text_item.get("marks") {
                        for mark in marks {
                            if let Some((loro_key, loro_val)) = pm_mark_json_to_loro(mark) {
                                pending_marks.push((
                                    char_pos..(char_pos + char_len),
                                    loro_key,
                                    loro_val,
                                ));
                            }
                        }
                    }
                    char_pos += char_len;
                }
                idx += 1;
            }
            for (range, loro_key, loro_val) in pending_marks {
                text_container.mark(range, &loro_key, loro_val)?;
            }
        } else {
            insert_pm_node(parent_list, parent_list.len(), item)?;
            idx += 1;
        }
    }

    Ok(())
}

pub(crate) fn insert_pm_node(
    parent_list: &LoroList,
    index: usize,
    item: &JsonValue,
) -> Result<LoroMap, CoreError> {
    let item_type = item
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| CoreError::InvalidInput("PM node missing 'type'".to_owned()))?;
    let child_map = parent_list.insert_container(index, LoroMap::new())?;
    child_map.insert(NODE_NAME_KEY, item_type)?;
    let attrs = get_or_insert_map(&child_map, ATTRIBUTES_KEY)?;
    if let Some(JsonValue::Object(fields)) = item.get("attrs") {
        for (key, value) in fields {
            if !value.is_null() {
                attrs.insert(key, json_to_loro_value(value))?;
            }
        }
    }
    let children = get_or_insert_list(&child_map, CHILDREN_KEY)?;
    populate_children_from_pm(&children, item.get("content"))?;
    Ok(child_map)
}

fn pm_mark_json_to_loro(mark: &JsonValue) -> Option<(String, LoroValue)> {
    let mark_type = mark.get("type").and_then(JsonValue::as_str)?;
    let attrs_val = mark
        .get("attrs")
        .map(json_to_loro_value)
        .unwrap_or_else(|| LoroValue::Map(Default::default()));

    if mark_type == "suggestionInsert" || mark_type == "suggestionDelete" {
        let id = mark
            .get("attrs")
            .and_then(|a| a.get("id"))
            .and_then(JsonValue::as_str)?;
        return Some((format!("{mark_type}:{id}"), attrs_val));
    }
    if mark_type == "suggestionFormat" {
        let attrs = mark.get("attrs")?;
        let id = attrs.get("id").and_then(JsonValue::as_str)?;
        let target = attrs.get("markType").and_then(JsonValue::as_str)?;
        return Some((format!("suggestionFormat:{id}:{target}"), attrs_val));
    }

    Some((mark_type.to_owned(), attrs_val))
}

pub(crate) fn json_to_loro_value(val: &JsonValue) -> LoroValue {
    match val {
        JsonValue::Null => LoroValue::Null,
        JsonValue::Bool(b) => LoroValue::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                LoroValue::I64(i)
            } else if let Some(f) = n.as_f64() {
                LoroValue::Double(f)
            } else {
                LoroValue::Null
            }
        }
        JsonValue::String(s) => LoroValue::String(s.clone().into()),
        JsonValue::Array(arr) => {
            let vec: Vec<LoroValue> = arr.iter().map(json_to_loro_value).collect();
            LoroValue::List(vec.into())
        }
        JsonValue::Object(obj) => {
            let mut map = std::collections::HashMap::with_capacity(obj.len());
            for (k, v) in obj {
                map.insert(k.clone(), json_to_loro_value(v));
            }
            LoroValue::Map(map.into())
        }
    }
}

/// Computes structural and collaboration summary metrics for a `LoroDoc`.
pub fn summarize_doc(doc: &LoroDoc) -> Result<DocSummary, CoreError> {
    validate_doc_schema(doc)?;
    Ok(summarize_doc_validated(doc))
}

pub(crate) fn summarize_doc_validated(doc: &LoroDoc) -> DocSummary {
    let root = doc.get_map(ROOT_DOC_KEY);
    let mut summary = DocSummary::default();
    let mut suggestion_ids = BTreeSet::new();

    if let Some(ValueOrContainer::Container(Container::List(children))) = root.get(CHILDREN_KEY) {
        summary.block_count = children.len();
        for idx in 0..children.len() {
            if let Some(ValueOrContainer::Container(Container::Map(child_map))) = children.get(idx)
            {
                accumulate_summary(&child_map, &mut summary, &mut suggestion_ids);
            }
        }
    }

    summary.open_suggestion_count = suggestion_ids.len();
    summary
}

fn accumulate_summary(
    map: &LoroMap,
    summary: &mut DocSummary,
    suggestion_ids: &mut BTreeSet<String>,
) {
    let Ok(node_name) = read_node_name(map) else {
        return;
    };

    match node_name.as_str() {
        "heading" => summary.heading_count += 1,
        "taskItem" => {
            summary.task_count += 1;
            if let Some(ValueOrContainer::Container(Container::Map(attrs))) =
                map.get(ATTRIBUTES_KEY)
            {
                if matches!(
                    attrs.get("checked"),
                    Some(ValueOrContainer::Value(LoroValue::Bool(true)))
                ) {
                    summary.checked_task_count += 1;
                }
            }
        }
        "codeBlock" => summary.code_block_count += 1,
        "table" => summary.table_count += 1,
        _ => {}
    }

    if let Some(LoroValue::Map(block)) = block_suggestion(map) {
        if let Some(LoroValue::String(id)) = block.get("id") {
            suggestion_ids.insert(id.to_string());
        }
    }

    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return;
    };

    for idx in 0..children.len() {
        match children.get(idx) {
            Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                accumulate_summary(&child_map, summary, suggestion_ids);
            }
            Some(ValueOrContainer::Container(Container::Text(text))) => {
                let s = text.to_string();
                summary.char_count += s.chars().count();
                summary.word_count += s.split_whitespace().count();
                if let LoroValue::List(runs) = text.get_richtext_value() {
                    for run in runs.iter() {
                        if let LoroValue::Map(run_map) = run {
                            if let Some(LoroValue::Map(attrs)) = run_map.get("attributes") {
                                for (k, v) in attrs.iter() {
                                    if matches!(v, LoroValue::Null | LoroValue::Bool(false)) {
                                        continue;
                                    }
                                    if let Some(id) = k.strip_prefix("suggestionInsert:") {
                                        suggestion_ids.insert(id.to_owned());
                                    } else if let Some(id) = k.strip_prefix("suggestionDelete:") {
                                        suggestion_ids.insert(id.to_owned());
                                    } else if let Some(rest) = k.strip_prefix("suggestionFormat:") {
                                        if let Some((id, _)) = rest.split_once(':') {
                                            suggestion_ids.insert(id.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_expand_rules_match_spec() {
        let doc = LoroDoc::new();
        configure_loro_styles(&doc);

        let text = doc.get_text("probe");
        text.insert(0, "boldcodeins").unwrap();
        text.mark(0..4, "bold", LoroValue::Map(Default::default()))
            .unwrap();
        text.mark(4..8, "code", LoroValue::Map(Default::default()))
            .unwrap();
        text.mark(
            8..11,
            "suggestionInsert:sug_01",
            json_to_loro_value(&json!({
                "id": "sug_01",
                "authorId": "user:alice",
                "authorName": "Alice",
                "createdAt": 1000
            })),
        )
        .unwrap();

        // Typing right after "bold" (offset 4) should inherit bold (ExpandType::After).
        text.insert(4, "!").unwrap();
        // Typing right after "code" (now offset 9) should NOT inherit code (ExpandType::None).
        text.insert(9, "?").unwrap();
        // Typing right after "suggestionInsert:sug_01" (now offset 13) should NOT inherit suggestionInsert (ExpandType::None).
        text.insert(13, ".").unwrap();

        let runs = text.get_richtext_value().to_json_value();
        let arr = runs.as_array().expect("richtext runs array");

        assert_eq!(arr[0]["insert"], "bold!");
        assert!(arr[0]["attributes"]["bold"].is_object());

        assert_eq!(arr[1]["insert"], "code");
        assert!(arr[1]["attributes"]["code"].is_object());

        assert_eq!(arr[2]["insert"], "?");
        assert!(arr[2].get("attributes").is_none());

        assert_eq!(arr[3]["insert"], "ins");
        assert!(arr[3]["attributes"]["suggestionInsert:sug_01"].is_object());

        assert_eq!(arr[4]["insert"], ".");
        assert!(arr[4].get("attributes").is_none());
    }

    #[test]
    fn roundtrip_gfm_prosemirror_json_and_colon_suggestion_marks() {
        let doc = LoroDoc::new();
        let sample = json!({
            "type": "doc",
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 1 },
                    "content": [{ "type": "text", "text": "RFC-012: Storage Engine" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Use Postgres " },
                        {
                            "type": "text",
                            "text": "14",
                            "marks": [{
                                "type": "suggestionDelete",
                                "attrs": { "id": "sug_1", "authorId": "u:bob", "authorName": "Bob" }
                            }]
                        },
                        {
                            "type": "text",
                            "text": "16",
                            "marks": [{
                                "type": "suggestionInsert",
                                "attrs": { "id": "sug_1", "authorId": "u:bob", "authorName": "Bob" }
                            }]
                        }
                    ]
                },
                {
                    "type": "taskList",
                    "content": [
                        {
                            "type": "taskItem",
                            "attrs": { "checked": true },
                            "content": [
                                { "type": "paragraph", "content": [{ "type": "text", "text": "Verify WAL" }] }
                            ]
                        }
                    ]
                },
                {
                    "type": "codeBlock",
                    "attrs": { "language": "rust" },
                    "content": [{ "type": "text", "text": "fn main() {}" }]
                },
                {
                    "type": "table",
                    "content": [
                        {
                            "type": "tableRow",
                            "content": [
                                {
                                    "type": "tableHeader",
                                    "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Engine" }] }]
                                },
                                {
                                    "type": "tableCell",
                                    "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "SQLite" }] }]
                                }
                            ]
                        }
                    ]
                }
            ]
        });

        let raw = serde_json::to_vec(&sample).unwrap();
        import_prosemirror_json(&doc, &raw).unwrap();
        validate_doc_schema(&doc).unwrap();

        let summary = summarize_doc(&doc).unwrap();
        assert_eq!(summary.block_count, 5);
        assert_eq!(summary.heading_count, 1);
        assert_eq!(summary.task_count, 1);
        assert_eq!(summary.checked_task_count, 1);
        assert_eq!(summary.code_block_count, 1);
        assert_eq!(summary.table_count, 1);
        assert_eq!(summary.open_suggestion_count, 1);

        let full_bytes = export_prosemirror_json(&doc, ViewProjection::Full).unwrap();
        let full_val: JsonValue = serde_json::from_slice(&full_bytes).unwrap();
        assert_eq!(full_val["content"][1]["content"][1]["text"], "14");
        assert_eq!(full_val["content"][1]["content"][2]["text"], "16");

        let baseline_bytes =
            export_prosemirror_json(&doc, ViewProjection::AcceptedBaseline).unwrap();
        let baseline_val: JsonValue = serde_json::from_slice(&baseline_bytes).unwrap();
        // Clean baseline keeps unaccepted deletion "14" without redline mark and omits unaccepted insertion "16".
        let p_runs = baseline_val["content"][1]["content"].as_array().unwrap();
        let joined: String = p_runs.iter().filter_map(|r| r["text"].as_str()).collect();
        assert_eq!(joined, "Use Postgres 14");
    }

    #[test]
    fn schema_rejects_unknown_nodes_and_unsafe_links() {
        let doc = LoroDoc::new();
        init_empty_doc(&doc).unwrap();

        let bad_link = json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "click",
                    "marks": [{
                        "type": "link",
                        "attrs": { "href": "javascript:alert(1)" }
                    }]
                }]
            }]
        });
        let err = import_prosemirror_json(&doc, &serde_json::to_vec(&bad_link).unwrap())
            .expect_err("javascript: link must fail schema validation");
        assert!(matches!(
            err,
            CoreError::Schema(SchemaError::UnsafeLinkHref(_))
        ));

        let bad_node = json!({
            "type": "doc",
            "content": [{
                "type": "customCalloutBox",
                "content": []
            }]
        });
        let err2 = import_prosemirror_json(&doc, &serde_json::to_vec(&bad_node).unwrap())
            .expect_err("non-GFM node must fail schema validation");
        assert!(matches!(
            err2,
            CoreError::Schema(SchemaError::UnknownNodeName(_))
        ));
    }

    #[test]
    fn schema_rejects_protocol_relative_links_and_non_map_link_marks() {
        assert!(!is_safe_link_href("//evil.example/phish"));
        assert!(!is_safe_link_href("/\\evil.example/phish"));
        assert!(!is_safe_link_href("\\/evil.example/phish"));
        assert!(!is_safe_link_href("\\\\evil.example/phish"));
        assert!(!is_safe_link_href("/docs\\evil"));
        assert!(!is_safe_link_href("./foo\\bar"));
        assert!(is_safe_link_href("/docs/rfc-012"));
        assert!(is_safe_link_href("./relative/path"));
        assert!(is_safe_link_href("#section-1"));
        assert!(is_safe_link_href("https://example.com"));

        let doc = LoroDoc::new();
        init_empty_doc(&doc).unwrap();
        let proto_rel = json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "phish",
                    "marks": [{
                        "type": "link",
                        "attrs": { "href": "//evil.example/phish" }
                    }]
                }]
            }]
        });
        let err = import_prosemirror_json(&doc, &serde_json::to_vec(&proto_rel).unwrap())
            .expect_err("protocol-relative link href must be rejected");
        assert!(matches!(
            err,
            CoreError::Schema(SchemaError::UnsafeLinkHref(_))
        ));

        // Direct LoroText non-map link mark (e.g., Bool(true)) must fail validation.
        let raw_doc = LoroDoc::new();
        init_empty_doc(&raw_doc).unwrap();
        {
            let root = raw_doc.get_map(ROOT_DOC_KEY);
            let Some(ValueOrContainer::Container(Container::List(children))) =
                root.get(CHILDREN_KEY)
            else {
                panic!("missing doc.children");
            };
            let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
                panic!("missing paragraph");
            };
            let Some(ValueOrContainer::Container(Container::List(p_children))) =
                para.get(CHILDREN_KEY)
            else {
                panic!("missing paragraph.children");
            };
            let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
                panic!("missing text");
            };
            text.insert(0, "badlink").unwrap();
            text.mark(0..7, "link", LoroValue::Bool(true)).unwrap();
            raw_doc.commit();
        }
        assert!(matches!(
            validate_doc_schema(&raw_doc),
            Err(SchemaError::UnsafeLinkHref(_))
        ));

        // Map link mark missing string href must also fail validation.
        let missing_href_doc = LoroDoc::new();
        init_empty_doc(&missing_href_doc).unwrap();
        let missing_href = json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "broken",
                    "marks": [{
                        "type": "link",
                        "attrs": { "title": "no href here" }
                    }]
                }]
            }]
        });
        assert!(matches!(
            import_prosemirror_json(
                &missing_href_doc,
                &serde_json::to_vec(&missing_href).unwrap()
            ),
            Err(CoreError::Schema(SchemaError::UnsafeLinkHref(_)))
        ));
    }

    #[test]
    fn schema_validates_image_src_strictly() {
        assert!(is_safe_image_src("https://example.com/a.png"));
        assert!(is_safe_image_src("http://localhost:8080/a.png"));
        assert!(is_safe_image_src("/api/v1/attachments/abc"));
        assert!(!is_safe_image_src("/api/v1/attachments/"));
        assert!(!is_safe_image_src("//evil.example/x.png"));
        assert!(!is_safe_image_src("javascript:alert(1)"));
        assert!(!is_safe_image_src(
            "data:text/html,<script>alert(1)</script>"
        ));
        assert!(!is_safe_image_src("vbscript:msgbox(1)"));

        for safe_src in [
            "/api/v1/attachments/abc",
            "https://example.com/a.png",
            "http://127.0.0.1:8080/a.png",
        ] {
            let doc = LoroDoc::new();
            let valid = json!({
                "type": "doc",
                "content": [{
                    "type": "paragraph",
                    "content": [{
                        "type": "image",
                        "attrs": { "src": safe_src, "alt": "diagram" }
                    }]
                }]
            });
            import_prosemirror_json(&doc, &serde_json::to_vec(&valid).unwrap())
                .unwrap_or_else(|e| panic!("expected safe image src '{safe_src}' to pass: {e}"));
        }

        for unsafe_src in [
            "javascript:alert(1)",
            "data:text/html,<svg onload=alert(1)>",
            "//evil.example/x.png",
            "vbscript:foo",
            "",
        ] {
            let doc = LoroDoc::new();
            let invalid = json!({
                "type": "doc",
                "content": [{
                    "type": "paragraph",
                    "content": [{
                        "type": "image",
                        "attrs": { "src": unsafe_src }
                    }]
                }]
            });
            let err = import_prosemirror_json(&doc, &serde_json::to_vec(&invalid).unwrap())
                .expect_err(&format!("unsafe image src '{unsafe_src}' must fail"));
            assert!(matches!(
                err,
                CoreError::Schema(SchemaError::UnsafeImageSrc(_))
            ));
        }

        // Image with missing src attribute must fail.
        let doc = LoroDoc::new();
        let no_src = json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [{
                    "type": "image",
                    "attrs": { "alt": "missing src" }
                }]
            }]
        });
        assert!(matches!(
            import_prosemirror_json(&doc, &serde_json::to_vec(&no_src).unwrap()),
            Err(CoreError::Schema(SchemaError::UnsafeImageSrc(_)))
        ));
    }
}
