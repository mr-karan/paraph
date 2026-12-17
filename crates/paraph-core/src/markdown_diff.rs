mod parse;
pub(crate) mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use loro::{
    CommitOptions, Container, ContainerTrait, ExportMode, LoroDoc, LoroList, LoroMap, LoroText,
    LoroValue, ToJson, ValueOrContainer,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use similar::{capture_diff_slices_deadline, Algorithm, DiffTag};

use crate::schema::{block_source_digest, json_to_loro_value, read_node_name, source_group_digest};
use crate::{
    configure_loro_styles, CoreError, VerifiedActor, ATTRIBUTES_KEY, CHILDREN_KEY,
    MAX_SCHEMA_DEPTH, NODE_NAME_KEY, ROOT_DOC_KEY,
};

pub use parse::parse_markdown_to_blocks;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum WriteMode {
    DirectEdit,
    /// Paragraph and heading conversions stage a replacement block and preserve the accepted source.
    AsSuggestion {
        sug_id: String,
        now_ms: i64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownDiffStats {
    #[serde(default)]
    pub warnings: Vec<String>,
    pub blocks_unchanged: usize,
    pub blocks_modified: usize,
    pub blocks_inserted: usize,
    pub blocks_deleted: usize,
    pub superseded_suggestion_ids: Vec<String>,
}

pub(crate) fn node(kind: &str, attrs: Value, content: Vec<Value>) -> Value {
    json!({ "type": kind, "attrs": attrs, "content": content })
}

pub(crate) fn content(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn kind(node: &Value) -> &str {
    node["type"].as_str().unwrap_or_default()
}

pub(crate) fn compatible_kind(node: &Value) -> &str {
    match kind(node) {
        "paragraph" | "heading" => "paragraph",
        kind => kind,
    }
}

pub(crate) fn normalize_node(value: &Value, depth: usize) -> Result<Value, CoreError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(crate::SchemaError::ExceedsMaxDepth {
            max_depth: MAX_SCHEMA_DEPTH,
        }
        .into());
    }
    let invalid = |field| CoreError::InvalidInput(format!("invalid ProseMirror node {field}"));
    let kind = value["type"].as_str().ok_or_else(|| invalid("type"))?;
    let mut result = json!({"type": kind});
    if kind == "text" {
        result["text"] = json!(value["text"].as_str().ok_or_else(|| invalid("text"))?);
        if let Some(marks) = value.get("marks") {
            let mut canonical = Vec::new();
            for mark in marks.as_array().ok_or_else(|| invalid("marks"))? {
                let mark_type = mark["type"].as_str().ok_or_else(|| invalid("mark type"))?;
                if !mark["attrs"].is_null() && !mark["attrs"].is_object() {
                    return Err(invalid("mark attrs"));
                }
                let attrs = mark_attrs(mark_type, &mark["attrs"]);
                let mut mark = json!({"type": mark_type});
                if attrs.as_object().is_some_and(|attrs| !attrs.is_empty()) {
                    mark["attrs"] = attrs;
                }
                canonical.push(mark);
            }
            canonical.sort_by_cached_key(Value::to_string);
            canonical.dedup();
            if !canonical.is_empty() {
                result["marks"] = json!(canonical);
            }
        }
        return Ok(result);
    }

    if !value["attrs"].is_null() && !value["attrs"].is_object() {
        return Err(invalid("attrs"));
    }
    let mut attrs = value["attrs"].as_object().cloned().unwrap_or_default();
    attrs.retain(|key, value| {
        !value.is_null()
            && match kind {
                "heading" => key == "level",
                "orderedList" | "taskList" => key == "start",
                "footnoteReference" | "footnoteDefinition" => key == "label",
                "taskItem" => key == "checked",
                "tableCell" | "tableHeader" => key == "align",
                "image" => matches!(key.as_str(), "src" | "alt" | "title" | "href" | "linkTitle"),
                "codeBlock" => matches!(key.as_str(), "language" | "lang"),
                _ => false,
            }
    });
    if let Some(marker) = value["attrs"]
        .get("suggestionBlock")
        .filter(|value| !value.is_null())
    {
        attrs.insert("suggestionBlock".into(), marker.clone());
    }
    match kind {
        "heading" => {
            attrs.entry("level").or_insert(json!(1));
        }
        "orderedList" => {
            attrs.entry("start").or_insert(json!(1));
        }
        "taskItem" => {
            attrs.entry("checked").or_insert(json!(false));
        }
        "image" => {
            attrs.entry("alt").or_insert(json!(""));
            if attrs.get("title").is_some_and(|value| value == "") {
                attrs.remove("title");
            }
        }
        "codeBlock" => {
            let legacy = attrs.remove("lang");
            if let Some(language) = legacy {
                attrs.entry("language").or_insert(language);
            }
            if attrs.get("language").is_some_and(|value| value == "") {
                attrs.remove("language");
            }
        }
        _ => {}
    }
    if !attrs.is_empty() {
        result["attrs"] = json!(attrs);
    }
    if !value["content"].is_null() && !value["content"].is_array() {
        return Err(invalid("content"));
    }
    let mut children = Vec::new();
    for child in content(value) {
        append_normalized(&mut children, normalize_node(child, depth + 1)?);
    }
    if !children.is_empty() {
        result["content"] = json!(children);
    }
    Ok(result)
}

fn append_normalized(children: &mut Vec<Value>, child: Value) {
    if let Some(text) = child["text"].as_str() {
        if text.is_empty() {
            return;
        }
        if let Some(last) = children.last_mut() {
            if last["type"] == "text" && last["marks"] == child["marks"] {
                let mut combined = last["text"].as_str().unwrap_or_default().to_owned();
                combined.push_str(text);
                last["text"] = json!(combined);
                return;
            }
        }
    }
    children.push(child);
}

#[derive(Clone, Copy)]
pub(crate) enum Match {
    Equal(usize, usize),
    Modify(usize, usize),
    Delete(usize),
    Insert(usize),
}

pub(crate) type DiffRanges = (DiffTag, Range<usize>, Range<usize>);

pub(crate) fn bounded_diff<T: Eq + Ord + std::hash::Hash>(old: &[T], new: &[T]) -> Vec<DiffRanges> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_len = old.len() - prefix - suffix;
    let new_len = new.len() - prefix - suffix;
    if old_len.saturating_mul(new_len) <= 1_000_000 {
        let deadline = Some(similar::Instant::now() + std::time::Duration::from_millis(50));
        // Myers can report a stale index on the empty side of an insertion or deletion.
        // The operation lengths give contiguous ranges on both sides of the edit.
        let (mut old_cursor, mut new_cursor) = (0, 0);
        return capture_diff_slices_deadline(Algorithm::Myers, old, new, deadline)
            .into_iter()
            .map(|op| {
                let (tag, from, to) = op.as_tag_tuple();
                let before = old_cursor..old_cursor + from.len();
                let after = new_cursor..new_cursor + to.len();
                (old_cursor, new_cursor) = (before.end, after.end);
                (tag, before, after)
            })
            .collect();
    }
    let mut ops = Vec::with_capacity(3);
    if prefix > 0 {
        ops.push((DiffTag::Equal, 0..prefix, 0..prefix));
    }
    ops.push((
        DiffTag::Replace,
        prefix..old.len() - suffix,
        prefix..new.len() - suffix,
    ));
    if suffix > 0 {
        ops.push((
            DiffTag::Equal,
            old.len() - suffix..old.len(),
            new.len() - suffix..new.len(),
        ));
    }
    ops
}

pub(crate) fn match_sequence(
    old: &[Value],
    new: &[Value],
    key: impl Fn(&Value) -> &str,
) -> Vec<Match> {
    // Intern normalized trees for Myers so it compares small keys. The map checks
    // structural equality as well as the hash, including in the collision case.
    let mut intern = std::collections::HashMap::new();
    let mut id = 0;
    let mut intern_key = |value| {
        *intern.entry(value).or_insert_with(|| {
            id += 1;
            id
        })
    };
    let old_ids: Vec<_> = old.iter().map(&mut intern_key).collect();
    let new_ids: Vec<_> = new.iter().map(&mut intern_key).collect();
    let mut matches = Vec::new();
    for (tag, before, after) in bounded_diff(&old_ids, &new_ids) {
        if tag == DiffTag::Equal {
            matches.extend(before.zip(after).map(|(i, j)| Match::Equal(i, j)));
            continue;
        }
        let old_kinds: Vec<_> = old[before.clone()].iter().map(&key).collect();
        let new_kinds: Vec<_> = new[after.clone()].iter().map(&key).collect();
        for (tag, from, to) in bounded_diff(&old_kinds, &new_kinds) {
            let from = from.start + before.start..from.end + before.start;
            let to = to.start + after.start..to.end + after.start;
            if tag == DiffTag::Equal {
                matches.extend(from.zip(to).map(|(i, j)| Match::Modify(i, j)));
            } else {
                matches.extend(from.map(Match::Delete));
                matches.extend(to.map(Match::Insert));
            }
        }
    }
    matches
}

type Marks = BTreeMap<String, Value>;

struct Glyph {
    text: char,
    marks: Rc<Marks>,
}

fn suggestion_id(key: &str) -> Option<&str> {
    let (kind, rest) = key.split_once(':')?;
    match kind {
        "suggestionInsert" | "suggestionDelete" => Some(rest),
        "suggestionFormat" => rest.split_once(':').map(|(id, _)| id),
        _ => None,
    }
}

fn baseline_visible(marks: &Marks) -> bool {
    !marks.keys().any(|key| key.starts_with("suggestionInsert:"))
}

fn live_runs(text: &LoroText) -> Vec<(String, Marks)> {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        unreachable!("Loro rich text is a list of runs")
    };
    runs.iter()
        .map(|run| {
            let LoroValue::Map(run) = run else {
                unreachable!()
            };
            let LoroValue::String(text) = &run["insert"] else {
                unreachable!()
            };
            let marks: Marks = match run.get("attributes") {
                Some(LoroValue::Map(attrs)) => attrs
                    .iter()
                    .filter(|(_, value)| !matches!(value, LoroValue::Null | LoroValue::Bool(false)))
                    .map(|(key, value)| (key.clone(), value.to_json_value()))
                    .collect(),
                _ => Marks::new(),
            };
            (text.to_string(), marks)
        })
        .collect()
}

fn glyphs(text: &str, marks: Marks) -> impl Iterator<Item = Glyph> + '_ {
    let marks = Rc::new(marks);
    text.chars().map(move |text| Glyph {
        text,
        marks: Rc::clone(&marks),
    })
}

fn live_glyphs(text: &LoroText) -> Vec<Glyph> {
    let mut result = Vec::with_capacity(text.len_unicode());
    for (text, marks) in live_runs(text) {
        result.extend(glyphs(&text, marks));
    }
    result
}

fn mark_attrs(kind: &str, value: &Value) -> Value {
    let mut attrs = value.as_object().cloned().unwrap_or_default();
    attrs.retain(|key, value| {
        !value.is_null()
            && match kind {
                "link" => matches!(key.as_str(), "href" | "title"),
                "suggestionInsert" | "suggestionDelete" | "suggestionFormat" => true,
                _ => false,
            }
    });
    if attrs.get("title").is_some_and(|value| value == "") {
        attrs.remove("title");
    }
    json!(attrs)
}

fn baseline_runs(text: &LoroText) -> Vec<Value> {
    let mut result = Vec::new();
    for (text, marks) in live_runs(text) {
        if !baseline_visible(&marks) {
            continue;
        }
        let mut marks: Vec<_> = marks
            .into_iter()
            .filter(|(key, _)| suggestion_id(key).is_none())
            .map(|(key, attrs)| {
                let attrs = mark_attrs(&key, &attrs);
                if attrs.as_object().is_some_and(serde_json::Map::is_empty) {
                    json!({"type": key})
                } else {
                    json!({"type": key, "attrs": attrs})
                }
            })
            .collect();
        let mut run = json!({"type": "text", "text": text});
        if !marks.is_empty() {
            marks.sort_by_cached_key(Value::to_string);
            run["marks"] = json!(marks);
        }
        append_normalized(&mut result, run);
    }
    result
}

fn target_glyphs(runs: &[Value]) -> Vec<Glyph> {
    runs.iter()
        .flat_map(|run| {
            let marks = run["marks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|mark| {
                    (
                        kind(mark).to_owned(),
                        mark_attrs(kind(mark), &mark["attrs"]),
                    )
                })
                .collect();
            glyphs(run["text"].as_str().unwrap_or_default(), marks)
        })
        .collect()
}

fn child_list(map: &LoroMap) -> Option<LoroList> {
    match map.get(CHILDREN_KEY) {
        Some(ValueOrContainer::Container(Container::List(list))) => Some(list),
        _ => None,
    }
}

fn attr_map(map: &LoroMap) -> Option<LoroMap> {
    match map.get(ATTRIBUTES_KEY) {
        Some(ValueOrContainer::Container(Container::Map(attrs))) => Some(attrs),
        _ => None,
    }
}

fn read_attrs(map: &LoroMap) -> Value {
    attr_map(map).map_or(Value::Null, |attrs| attrs.get_deep_value().to_json_value())
}

fn text_group(runs: Vec<Value>) -> Value {
    json!({"type": "text", "content": runs})
}

fn group_inline(children: &[Value]) -> Vec<Value> {
    let mut groups = Vec::new();
    let mut runs = Vec::new();
    for child in children {
        if kind(child) == "text" {
            runs.push(child.clone());
        } else {
            if !runs.is_empty() {
                groups.push(text_group(std::mem::take(&mut runs)));
            }
            groups.push(child.clone());
        }
    }
    if !runs.is_empty() {
        groups.push(text_group(runs));
    }
    groups
}

struct LiveItem {
    list: LoroList,
    index: usize,
    value: Value,
    container: LiveContainer,
}

enum LiveContainer {
    Map(LoroMap),
    Text(Vec<LoroText>),
}

fn live_items(list: &LoroList) -> Result<Vec<LiveItem>, CoreError> {
    let mut items: Vec<LiveItem> = Vec::new();
    for index in 0..list.len() {
        let Some(ValueOrContainer::Container(container)) = list.get(index) else {
            unreachable!()
        };
        match container {
            Container::Map(map) => {
                let mut attrs = read_attrs(&map);
                let suggestion = attrs
                    .as_object_mut()
                    .and_then(|attrs| attrs.remove("suggestionBlock"));
                let op = suggestion.as_ref().and_then(|value| value["op"].as_str());
                if matches!(op, Some("insert" | "split")) {
                    continue;
                }
                let name = read_node_name(&map)?;
                let mut children = Vec::new();
                if let Some(list) = child_list(&map) {
                    for item in live_items(&list)? {
                        if kind(&item.value) == "text" {
                            children.extend_from_slice(content(&item.value));
                        } else {
                            children.push(item.value);
                        }
                    }
                    if children.is_empty()
                        && matches!(name.as_str(), "paragraph" | "heading" | "codeBlock")
                        && (0..list.len()).any(|i| match list.get(i) {
                            Some(ValueOrContainer::Container(Container::Text(text))) => {
                                !text.is_empty()
                            }
                            Some(ValueOrContainer::Container(Container::Map(_))) => true,
                            _ => false,
                        })
                    {
                        continue;
                    }
                }
                let item = LiveItem {
                    list: list.clone(),
                    index,
                    value: normalize_node(&node(&name, attrs, children), 0)?,
                    container: LiveContainer::Map(map),
                };
                items.push(item);
            }
            Container::Text(text) => append_live_item(
                &mut items,
                LiveItem {
                    list: list.clone(),
                    index,
                    value: text_group(baseline_runs(&text)),
                    container: LiveContainer::Text(vec![text]),
                },
            ),
            _ => unreachable!("validated list child"),
        }
    }
    Ok(items)
}

fn append_live_item(items: &mut Vec<LiveItem>, item: LiveItem) {
    if let LiveContainer::Text(texts) = &item.container {
        if let Some(previous) = items.last_mut().filter(|item| kind(&item.value) == "text") {
            let mut merged = content(&previous.value).to_vec();
            for run in content(&item.value) {
                append_normalized(&mut merged, run.clone());
            }
            previous.value = text_group(merged);
            let LiveContainer::Text(previous_texts) = &mut previous.container else {
                unreachable!()
            };
            previous_texts.extend(texts.iter().cloned());
            return;
        }
    }
    items.push(item);
}

fn collect_suggestion_ids(map: &LoroMap, ids: &mut BTreeSet<String>) {
    ids.extend(
        read_attrs(map)["suggestionBlock"]["id"]
            .as_str()
            .map(str::to_owned),
    );
    if let Some(list) = child_list(map) {
        for index in 0..list.len() {
            match list.get(index) {
                Some(ValueOrContainer::Container(Container::Map(child))) => {
                    collect_suggestion_ids(&child, ids)
                }
                Some(ValueOrContainer::Container(Container::Text(text))) => {
                    ids.extend(
                        live_runs(&text)
                            .iter()
                            .flat_map(|(_, marks)| marks.keys())
                            .filter_map(|key| suggestion_id(key).map(str::to_owned)),
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}

struct Editor<'a> {
    anchored_texts: &'a BTreeSet<String>,
    meta: Option<Value>,
    superseded: BTreeSet<String>,
}

impl Editor<'_> {
    fn id(&self) -> Option<&str> {
        self.meta.as_ref().and_then(|meta| meta["id"].as_str())
    }

    fn block_meta(&self, op: &str) -> Option<Value> {
        let mut meta = self.meta.clone()?;
        meta["op"] = json!(op);
        Some(meta)
    }

    fn format_meta(&self, mark: &str, attrs: Option<&Value>) -> Option<Value> {
        let mut meta = self.block_meta(if attrs.is_some() { "add" } else { "remove" })?;
        meta["markType"] = json!(mark);
        meta["markAttrs"] = attrs.cloned().unwrap_or(Value::Null);
        Some(meta)
    }

    fn write_new(
        &mut self,
        list: &LoroList,
        index: usize,
        value: &Value,
        source_group: Option<&str>,
    ) -> Result<(), CoreError> {
        if kind(value) == "text" {
            let text = list.insert_container(index, LoroText::new())?;
            self.edit_text(&[text], &target_glyphs(content(value)))?;
        } else {
            let map = list.insert_container(index, LoroMap::new())?;
            map.insert(NODE_NAME_KEY, kind(value))?;
            let attrs = map.insert_container(ATTRIBUTES_KEY, LoroMap::new())?;
            if let Some(values) = value["attrs"].as_object() {
                for (key, value) in values {
                    attrs.insert(key, json_to_loro_value(value))?;
                }
            }
            if let Some(mut meta) = self.block_meta("insert") {
                if let Some(group) = source_group {
                    meta["sourceGroup"] = group.into();
                }
                attrs.insert("suggestionBlock", json_to_loro_value(&meta))?;
            }
            let children = map.insert_container(CHILDREN_KEY, LoroList::new())?;
            for (index, child) in group_inline(content(value)).iter().enumerate() {
                self.write_new(&children, index, child, None)?;
            }
        }
        Ok(())
    }

    fn replace_attrs(
        &mut self,
        map: &LoroMap,
        old: &Value,
        target: &Value,
    ) -> Result<(), CoreError> {
        if old["attrs"] == target["attrs"] {
            return Ok(());
        }
        let attrs = match attr_map(map) {
            Some(attrs) => attrs,
            None => map.insert_container(ATTRIBUTES_KEY, LoroMap::new())?,
        };
        if kind(old) == "codeBlock" && attrs.get("lang").is_some() {
            attrs.delete("lang")?;
        }
        let live_attrs = read_attrs(map);
        let marker = &live_attrs["suggestionBlock"];
        if let Some(id) = marker["id"]
            .as_str()
            .filter(|_| marker["sourceGroup"].is_null())
        {
            self.superseded.insert(id.to_owned());
            attrs.delete("suggestionBlock")?;
        }
        for key in old["attrs"]
            .as_object()
            .into_iter()
            .flat_map(|attrs| attrs.keys())
        {
            if target["attrs"][key].is_null() && attrs.get(key).is_some() {
                attrs.delete(key)?;
            }
        }
        for (key, value) in target["attrs"].as_object().into_iter().flatten() {
            if old["attrs"][key] != *value {
                attrs.insert(key, json_to_loro_value(value))?;
            }
        }
        Ok(())
    }

    fn edit_items(
        &mut self,
        last_list: &LoroList,
        live: Vec<LiveItem>,
        target: &[Value],
    ) -> Result<MarkdownDiffStats, CoreError> {
        let old: Vec<_> = live.iter().map(|item| item.value.clone()).collect();
        let insert_at = (last_list.clone(), last_list.len());
        let steps = match_sequence(&old, target, compatible_kind);
        self.edit_matched_items(insert_at, &live, target, steps)
    }

    fn edit_matched_items(
        &mut self,
        mut insert_at: (LoroList, usize),
        live: &[LiveItem],
        target: &[Value],
        steps: Vec<Match>,
    ) -> Result<MarkdownDiffStats, CoreError> {
        let mut stats = MarkdownDiffStats::default();
        for step in steps.into_iter().rev() {
            let item = match step {
                Match::Equal(i, _) => {
                    stats.blocks_unchanged += 1;
                    &live[i]
                }
                Match::Modify(i, j) => {
                    stats.blocks_modified += 1;
                    self.edit_item(&live[i], &target[j])?;
                    &live[i]
                }
                Match::Insert(j) => {
                    stats.blocks_inserted += 1;
                    self.write_new(&insert_at.0, insert_at.1, &target[j], None)?;
                    continue;
                }
                Match::Delete(i) => {
                    stats.blocks_deleted += 1;
                    self.delete_item(&live[i])?;
                    &live[i]
                }
            };
            insert_at = (item.list.clone(), item.index);
        }
        Ok(stats)
    }

    fn edit_item(&mut self, item: &LiveItem, target: &Value) -> Result<(), CoreError> {
        match &item.container {
            LiveContainer::Text(texts) => self.edit_text(texts, &target_glyphs(content(target))),
            LiveContainer::Map(primary) => {
                if let Some(mut meta) = self.block_meta("attr").filter(|_| {
                    kind(&item.value) != kind(target) || item.value["attrs"] != target["attrs"]
                }) {
                    let mut pending = BTreeSet::new();
                    collect_suggestion_ids(primary, &mut pending);
                    if !pending.is_empty() {
                        return Err(CoreError::InvalidInput(
                            "cannot replace a block with open suggestions".into(),
                        ));
                    }
                    meta["sourceDigest"] = block_source_digest(primary)?.into();
                    let source_group = source_group_digest([primary.id()]);
                    meta["sourceGroup"] = source_group.clone().into();
                    set_block_suggestion(primary, &meta)?;
                    return self.write_new(&item.list, item.index + 1, target, Some(&source_group));
                }
                if kind(&item.value) != kind(target) {
                    primary.insert(NODE_NAME_KEY, kind(target))?;
                }
                self.replace_attrs(primary, &item.value, target)?;
                if content(&item.value) == content(target) {
                    return Ok(());
                }
                if self.meta.is_none() {
                    let attrs = read_attrs(primary);
                    if attrs["suggestionBlock"]["op"] == "delete"
                        && attrs["suggestionBlock"]["sourceGroup"].is_null()
                    {
                        if let Some(id) = attrs["suggestionBlock"]["id"].as_str() {
                            self.superseded.insert(id.to_owned());
                            if let Some(attrs) = attr_map(primary) {
                                attrs.delete("suggestionBlock")?;
                            }
                        }
                    }
                }
                let children = match child_list(primary) {
                    Some(list) => list,
                    None => primary.insert_container(CHILDREN_KEY, LoroList::new())?,
                };
                self.edit_items(
                    &children,
                    live_items(&children)?,
                    &group_inline(content(target)),
                )?;
                Ok(())
            }
        }
    }

    fn delete_item(&mut self, item: &LiveItem) -> Result<(), CoreError> {
        match &item.container {
            LiveContainer::Text(texts) => self.edit_text(texts, &[]),
            LiveContainer::Map(map) => {
                if let Some(mut meta) = self.block_meta("delete") {
                    meta["sourceDigest"] = block_source_digest(map)?.into();
                    set_block_suggestion(map, &meta)?;
                } else {
                    collect_suggestion_ids(map, &mut self.superseded);
                    item.list.delete(item.index, 1)?;
                }
                Ok(())
            }
        }
    }
}

fn set_block_suggestion(map: &LoroMap, meta: &Value) -> Result<(), CoreError> {
    if !read_attrs(map)["suggestionBlock"].is_null() {
        return Err(CoreError::InvalidInput(
            "block already has an open suggestion".to_owned(),
        ));
    }
    let attrs = match attr_map(map) {
        Some(attrs) => attrs,
        None => map.insert_container(ATTRIBUTES_KEY, LoroMap::new())?,
    };
    attrs.insert("suggestionBlock", json_to_loro_value(meta))?;
    Ok(())
}

/// Applies a Markdown source edit against the accepted baseline.
pub fn apply_raw_markdown_edit(
    doc: &LoroDoc,
    new_markdown: &str,
    mode: WriteMode,
    actor: &VerifiedActor,
) -> Result<MarkdownDiffStats, CoreError> {
    apply_raw_markdown_edit_with_anchors(doc, new_markdown, mode, actor, &BTreeSet::new())
}

/// Preserve equal glyphs in text containers referenced by external comment cursors.
pub fn apply_raw_markdown_edit_with_anchors(
    doc: &LoroDoc,
    new_markdown: &str,
    mode: WriteMode,
    actor: &VerifiedActor,
    anchored_texts: &BTreeSet<String>,
) -> Result<MarkdownDiffStats, CoreError> {
    let meta = match mode {
        WriteMode::DirectEdit if actor.role.can_edit() => None,
        WriteMode::AsSuggestion { sug_id, now_ms } if actor.role.can_suggest() => {
            if sug_id.is_empty() || sug_id.contains(':') || actor.actor_key.is_empty() {
                return Err(CoreError::InvalidInput(
                    "invalid suggestion id or actor key".to_owned(),
                ));
            }
            Some(json!({
                "id": sug_id, "authorId": actor.actor_key, "authorName": actor.display_name,
                "createdAt": now_ms, "parentId": null
            }))
        }
        _ => {
            return Err(CoreError::PermissionDenied(
                "actor cannot apply this Markdown edit".to_owned(),
            ))
        }
    };
    let mut warnings = Vec::new();
    let (target, sources): (Vec<_>, Vec<_>) =
        parse::parse_markdown_with_sources(new_markdown, &mut warnings)?
            .into_iter()
            .unzip();
    if new_markdown
        == crate::project_markdown(doc, crate::MarkdownExportMode::AcceptedBaseline)?.markdown
    {
        return Ok(MarkdownDiffStats {
            warnings,
            blocks_unchanged: target.len(),
            ..MarkdownDiffStats::default()
        });
    }
    if doc.is_detached() && !doc.is_detached_editing_enabled() {
        return Err(loro::LoroError::EditWhenDetached.into());
    }
    let mut editor = Editor {
        anchored_texts,
        meta,
        superseded: BTreeSet::new(),
    };
    if let Some(id) = editor.id() {
        if crate::suggest::doc_contains_suggestion_id(doc, id) {
            return Err(CoreError::InvalidInput(format!(
                "suggestion '{id}' already exists"
            )));
        }
        let trial = doc.fork();
        let version = trial.oplog_vv();
        apply_edit(
            &trial,
            &target,
            &sources,
            &mut Editor {
                anchored_texts,
                meta: editor.meta.clone(),
                superseded: BTreeSet::new(),
            },
        )?;
        let update = trial.export(ExportMode::updates(&version))?;
        crate::validate_suggest_update(doc, &mut None, &update, actor, usize::MAX)
            .map_err(|error| CoreError::InvalidInput(error.to_string()))?;
    }
    let mut stats = apply_edit(doc, &target, &sources, &mut editor)?;
    if !editor.superseded.is_empty() {
        let mut remaining = BTreeSet::new();
        collect_suggestion_ids(&doc.get_map(ROOT_DOC_KEY), &mut remaining);
        editor.superseded.retain(|id| !remaining.contains(id));
    }
    stats.warnings = warnings;
    stats.superseded_suggestion_ids = editor.superseded.into_iter().collect();
    Ok(stats)
}

fn match_projected_blocks(
    live: &[LiveItem],
    target: &[Value],
    sources: &[Option<&str>],
) -> Result<Vec<Match>, CoreError> {
    if live.len() == 1 && live[0].value == json!({"type": "paragraph"}) {
        return Ok(match_sequence(
            std::slice::from_ref(&live[0].value),
            target,
            compatible_kind,
        ));
    }
    let projected = live
        .iter()
        .map(|item| match &item.container {
            LiveContainer::Map(map) => crate::markdown::project_baseline_block(map).map(|source| {
                source.map(|source| source.trim_end_matches(['\r', '\n']).to_owned())
            }),
            LiveContainer::Text(_) => Ok(None),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Empty paragraphs have no parser event. Keep them at their existing positions.
    let visible: Vec<_> = projected
        .iter()
        .enumerate()
        .filter(|(_, source)| source.as_deref() != Some(""))
        .map(|(i, _)| i)
        .collect();
    let old_sources: Vec<_> = visible
        .iter()
        .map(|&i| (0, projected[i].as_deref()))
        .collect();
    let new_sources: Vec<_> = sources
        .iter()
        .map(|source| (u8::from(source.is_none()), *source))
        .collect();
    let anchors = bounded_diff(&old_sources, &new_sources)
        .into_iter()
        .filter_map(|(tag, old, new)| (tag == DiffTag::Equal).then(|| old.zip(new)))
        .flatten()
        .map(|(i, j)| (i, j, true))
        .chain(std::iter::once((visible.len(), target.len(), false)));
    let mut matches = Vec::new();
    let mut next_live = 0;
    let mut next_old = 0;
    let mut next_new = 0;
    for (old_anchor, new_anchor, is_match) in anchors {
        let mut old_cursor = next_old;
        let old: Vec<_> = visible[next_old..old_anchor]
            .iter()
            .map(|&i| live[i].value.clone())
            .collect();
        let new = &target[next_new..new_anchor];
        for step in match_sequence(&old, new, compatible_kind) {
            let (old_index, step) = match step {
                Match::Equal(i, j) => {
                    let i = visible[next_old + i];
                    (i, Match::Equal(i, next_new + j))
                }
                Match::Modify(i, j) => {
                    let i = visible[next_old + i];
                    (i, Match::Modify(i, next_new + j))
                }
                Match::Delete(i) => {
                    let i = visible[next_old + i];
                    (i, Match::Delete(i))
                }
                Match::Insert(j) => {
                    let next_visible = visible.get(old_cursor).copied().unwrap_or(live.len());
                    matches.extend((next_live..next_visible).map(|i| Match::Equal(i, 0)));
                    next_live = next_visible;
                    matches.push(Match::Insert(next_new + j));
                    continue;
                }
            };
            old_cursor += 1;
            matches.extend((next_live..old_index).map(|i| Match::Equal(i, 0)));
            matches.push(step);
            next_live = old_index + 1;
        }
        let anchor_live = visible.get(old_anchor).copied().unwrap_or(live.len());
        matches.extend((next_live..anchor_live).map(|i| Match::Equal(i, 0)));
        if is_match {
            matches.push(Match::Equal(anchor_live, new_anchor));
        }
        next_live = anchor_live + 1;
        next_old = old_anchor + 1;
        next_new = new_anchor + 1;
    }
    if sources == [None] && visible.len() != live.len() {
        matches.retain(|step| !matches!(step, Match::Insert(_)));
    }
    Ok(matches)
}

fn apply_edit(
    doc: &LoroDoc,
    target: &[Value],
    sources: &[Option<&str>],
    editor: &mut Editor<'_>,
) -> Result<MarkdownDiffStats, CoreError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    let children = child_list(&root).expect("validated document has a block list");
    configure_loro_styles(doc);
    let live = live_items(&children)?;
    let stats = if live.is_empty() && target == [json!({"type": "paragraph"})] {
        MarkdownDiffStats::default()
    } else {
        let steps = match_projected_blocks(&live, target, sources)?;
        editor.edit_matched_items((children.clone(), children.len()), &live, target, steps)?
    };
    doc.commit_with(CommitOptions::new().origin("local:raw-markdown"));
    Ok(stats)
}

type MarkPatch = BTreeMap<String, Option<Value>>;
type MarkSpans = BTreeMap<(usize, String), Vec<(Range<usize>, Option<Value>)>>;

impl Editor<'_> {
    fn mark_patch(&mut self, old: &Marks, new: &Marks) -> MarkPatch {
        let mut patch = MarkPatch::new();
        for key in old.keys().chain(new.keys()) {
            if suggestion_id(key).is_some() {
                continue;
            }
            let previous = old.get(key).map(|attrs| mark_attrs(key, attrs));
            let desired = new.get(key).map(|attrs| mark_attrs(key, attrs));
            if previous == desired {
                continue;
            }
            let (key, value) = if let Some(id) = self.id() {
                (
                    format!("suggestionFormat:{id}:{key}"),
                    self.format_meta(key, desired.as_ref()),
                )
            } else {
                (key.clone(), desired)
            };
            patch.insert(key, value);
        }
        patch
    }

    fn clear_conflicts(&mut self, old: &Marks, patch: &mut MarkPatch) {
        for key in old.keys() {
            if let Some(id) = suggestion_id(key) {
                self.superseded.insert(id.to_owned());
                patch.insert(key.clone(), None);
            }
        }
    }

    fn edit_text(&mut self, texts: &[LoroText], desired: &[Glyph]) -> Result<(), CoreError> {
        let snapshots: Vec<_> = texts.iter().map(live_glyphs).collect();
        let mut old = Vec::new();
        let mut insertion_gaps = Vec::new();
        let mut hidden = false;
        for (run, glyphs) in snapshots.iter().enumerate() {
            for (pos, glyph) in glyphs.iter().enumerate() {
                if !baseline_visible(&glyph.marks) {
                    hidden = true;
                    continue;
                }
                if hidden && !old.is_empty() {
                    insertion_gaps.push(old.len());
                }
                hidden = false;
                old.push(((run, pos), glyph));
            }
        }
        let old_chars: Vec<_> = old.iter().map(|(_, glyph)| glyph.text).collect();
        let new_chars: Vec<_> = desired.iter().map(|glyph| glyph.text).collect();
        let ops = if self.meta.is_some() {
            let anchored: Vec<_> = texts
                .iter()
                .map(|text| {
                    !self.anchored_texts.is_empty()
                        && self.anchored_texts.contains(&text.id().to_string())
                })
                .collect();
            let pinned: Vec<_> = old
                .iter()
                .map(|((run, _), glyph)| {
                    anchored[*run] || glyph.marks.keys().any(|key| suggestion_id(key).is_some())
                })
                .collect();
            words::diff(
                &old_chars,
                &new_chars,
                |&ch| ch,
                |equal, span| {
                    // Folding must preserve anchored glyphs and the position of pending insertions.
                    let first_gap = insertion_gaps.partition_point(|&gap| gap < span.start);
                    !pinned[equal].contains(&true)
                        && insertion_gaps
                            .get(first_gap)
                            .is_none_or(|&gap| gap > span.end)
                },
            )
        } else {
            // Direct edits preserve CRDT character identities for cursors and pending marks.
            bounded_diff(&old_chars, &new_chars)
        };
        for (tag, before, after) in ops.into_iter().rev() {
            if tag == DiffTag::Equal {
                let patches = before.zip(after).map(|(i, j)| {
                    let (position, glyph) = old[i];
                    let mut patch = self.mark_patch(&glyph.marks, &desired[j].marks);
                    if self.meta.is_none() && !patch.is_empty() {
                        self.clear_conflicts(&glyph.marks, &mut patch);
                    }
                    (position, patch)
                });
                apply_patches(texts, patches)?;
                continue;
            }

            let replaced = old.get(before.clone()).expect("diff range is valid");
            let insertion = if let (Some(&(first, _)), Some(&(last, _))) =
                (replaced.first(), replaced.last())
            {
                if let (Some(meta), Some(id)) = (&self.meta, self.id()) {
                    let key = format!("suggestionDelete:{id}");
                    for (run, range) in contiguous(replaced.iter().map(|&(pos, _)| pos)) {
                        crate::suggest::mark_deletion(
                            &texts[run],
                            range,
                            &key,
                            json_to_loro_value(meta),
                        )?;
                    }
                    (last.0, last.1 + 1)
                } else {
                    for run in (first.0..=last.0).rev() {
                        let glyphs = &snapshots[run];
                        let start = if run == first.0 { first.1 } else { 0 };
                        let end = if run == last.0 {
                            last.1 + 1
                        } else {
                            glyphs.len()
                        };
                        self.superseded.extend(
                            glyphs[start..end]
                                .iter()
                                .flat_map(|glyph| glyph.marks.keys())
                                .filter_map(|key| suggestion_id(key))
                                .map(str::to_owned),
                        );
                        if start < end {
                            texts[run].delete(start, end - start)?;
                        }
                    }
                    first
                }
            } else if let Some(&(position, _)) = old.get(before.start) {
                position
            } else if let Some(&((run, pos), _)) = old.last() {
                (run, pos + 1)
            } else {
                (0, 0)
            };
            if !after.is_empty() {
                self.insert_text(texts, insertion, &desired[after])?;
            }
        }
        Ok(())
    }

    fn insert_text(
        &mut self,
        texts: &[LoroText],
        (run, pos): (usize, usize),
        desired: &[Glyph],
    ) -> Result<(), CoreError> {
        let text = &texts[run];
        let inserted: String = desired.iter().map(|glyph| glyph.text).collect();
        text.insert(pos, &inserted)?;
        let actual = live_glyphs(text);
        let patches = desired.iter().enumerate().map(|(offset, glyph)| {
            let position = pos + offset;
            let old = &actual[position].marks;
            let mut patch = self.mark_patch(old, &glyph.marks);
            if let Some(id) = self.id() {
                patch.insert(format!("suggestionInsert:{id}"), self.meta.clone());
            } else {
                self.clear_conflicts(old, &mut patch);
            }
            ((run, position), patch)
        });
        apply_patches(texts, patches)
    }
}

fn contiguous(positions: impl Iterator<Item = (usize, usize)>) -> Vec<(usize, Range<usize>)> {
    let mut spans: Vec<(usize, Range<usize>)> = Vec::new();
    for (run, pos) in positions {
        if let Some((_, range)) = spans
            .last_mut()
            .filter(|(last, range)| *last == run && range.end == pos)
        {
            range.end += 1;
        } else {
            spans.push((run, pos..pos + 1));
        }
    }
    spans
}

fn apply_patches(
    texts: &[LoroText],
    patches: impl Iterator<Item = ((usize, usize), MarkPatch)>,
) -> Result<(), CoreError> {
    let mut spans = MarkSpans::new();
    for ((run, pos), patch) in patches {
        for (key, val) in patch {
            let changes = spans.entry((run, key)).or_default();
            if let Some((range, _)) = changes
                .last_mut()
                .filter(|(range, previous)| range.end == pos && *previous == val)
            {
                range.end += 1;
            } else {
                changes.push((pos..pos + 1, val));
            }
        }
    }
    for ((run, key), changes) in spans {
        for (range, value) in changes {
            if let Some(value) = value {
                texts[run].mark(range, &key, json_to_loro_value(&value))?;
            } else {
                texts[run].unmark(range, &key)?;
            }
        }
    }
    Ok(())
}
