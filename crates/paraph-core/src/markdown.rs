use std::collections::{BTreeMap, BTreeSet, HashMap};

use loro::{
    Container, ContainerTrait, LoroDoc, LoroList, LoroMap, LoroText, LoroValue, ValueOrContainer,
};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::schema::{
    block_op, block_suggestion, read_node_name, summarize_doc_validated, validate_doc_schema,
    BlockOp, DocSummary, ATTRIBUTES_KEY, CHILDREN_KEY, ROOT_DOC_KEY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownExportMode {
    AcceptedBaseline,
    CriticMarkup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedMarkdown {
    pub markdown: String,
    #[serde(default)]
    pub line_badges: Vec<LineBadge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedCommentSpan {
    pub comment_id: String,
    pub container_id: String,
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub author_name: String,
    pub body_preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineBadgeKind {
    Comment,
    Suggestion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineBadge {
    pub line: usize,
    pub kind: LineBadgeKind,
    pub count: usize,
}

#[derive(Default)]
struct Review<'a> {
    comments: &'a [ResolvedCommentSpan],
    by_container: HashMap<&'a str, Vec<usize>>,
    badges: bool,
}

#[derive(Default)]
struct Rendered {
    text: String,
    events: Vec<(usize, LineBadgeKind, String)>,
    breaks: usize,
}

impl Rendered {
    fn plain(text: String) -> Self {
        Self {
            breaks: line_breaks(&text),
            text,
            events: Vec::new(),
        }
    }

    fn push_str(&mut self, text: &str) {
        self.breaks += line_breaks(text);
        self.text.push_str(text);
    }

    fn append(&mut self, rendered: Self) {
        self.events.extend(
            rendered
                .events
                .into_iter()
                .map(|(line, kind, id)| (line + self.breaks, kind, id)),
        );
        self.push_str(&rendered.text);
    }

    fn replace_text(&mut self, text: String) {
        self.breaks = line_breaks(&text);
        self.text = text;
    }

    fn collapse_lines(&mut self, replacement: &str) {
        for (line, _, _) in &mut self.events {
            *line = 0;
        }
        self.replace_text(self.text.replace('\n', replacement));
    }

    fn join(items: impl IntoIterator<Item = Self>, separator: &str) -> Self {
        let mut result = Self::default();
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                result.push_str(separator);
            }
            result.append(item);
        }
        result
    }
}

fn line_breaks(text: &str) -> usize {
    text.bytes().filter(|&byte| byte == b'\n').count()
}

/// Projects the canonical `"doc"` container tree to lossless CommonMark + GFM Markdown.
pub fn project_markdown(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
) -> Result<ProjectedMarkdown, CoreError> {
    validate_doc_schema(doc)?;
    project_markdown_validated(doc, mode, &Review::default())
}

/// Validates schema once and projects both Markdown and structural `DocSummary`.
pub fn project_markdown_and_summary(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
) -> Result<(ProjectedMarkdown, DocSummary), CoreError> {
    validate_doc_schema(doc)?;
    let projected = project_markdown_validated(doc, mode, &Review::default())?;
    let summary = summarize_doc_validated(doc);
    Ok((projected, summary))
}

pub fn project_markdown_with_comments(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
    open_comments: &[ResolvedCommentSpan],
) -> Result<ProjectedMarkdown, CoreError> {
    validate_doc_schema(doc)?;
    let mut review = Review {
        comments: open_comments,
        badges: true,
        ..Review::default()
    };
    for (index, comment) in open_comments.iter().enumerate() {
        if comment.start_utf16 < comment.end_utf16 {
            review
                .by_container
                .entry(&comment.container_id)
                .or_default()
                .push(index);
        }
    }
    project_markdown_validated(doc, mode, &review)
}

fn project_markdown_validated(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> Result<ProjectedMarkdown, CoreError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    let blocks = render_child_blocks(&root, mode, false, review)?;
    let rendered = Rendered::join(blocks, "\n\n");
    let mut badges = BTreeMap::<_, BTreeSet<_>>::new();
    for (line, kind, id) in rendered.events {
        badges
            .entry((1 + line.min(rendered.breaks), kind))
            .or_default()
            .insert(id);
    }
    Ok(ProjectedMarkdown {
        markdown: rendered.text,
        line_badges: badges
            .into_iter()
            .map(|((line, kind), ids)| LineBadge {
                line,
                kind,
                count: ids.len(),
            })
            .collect(),
    })
}

fn annotate_block(map: &LoroMap, rendered: &mut Rendered, review: &Review<'_>) {
    if !review.badges {
        return;
    }
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = map.get(ATTRIBUTES_KEY) else {
        return;
    };
    let Some(ValueOrContainer::Value(LoroValue::Map(suggestion))) = attrs.get("suggestionBlock")
    else {
        return;
    };
    if let Some(LoroValue::String(id)) = suggestion.get("id") {
        rendered
            .events
            .push((0, LineBadgeKind::Suggestion, id.to_string()));
    }
}

fn suggestion_block_op(map: &LoroMap) -> Option<BlockOp> {
    block_suggestion(map).as_ref().and_then(block_op)
}

fn read_attr_string(map: &LoroMap, key: &str) -> Option<String> {
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = map.get(ATTRIBUTES_KEY) else {
        return None;
    };
    match attrs.get(key) {
        Some(ValueOrContainer::Value(LoroValue::String(s))) => Some(s.to_string()),
        _ => None,
    }
}

fn read_attr_i64(map: &LoroMap, key: &str) -> Option<i64> {
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = map.get(ATTRIBUTES_KEY) else {
        return None;
    };
    match attrs.get(key) {
        Some(ValueOrContainer::Value(LoroValue::I64(n))) => Some(n),
        Some(ValueOrContainer::Value(LoroValue::Double(f))) if f.fract() == 0.0 => Some(f as i64),
        _ => None,
    }
}

fn read_attr_bool(map: &LoroMap, key: &str) -> Option<bool> {
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = map.get(ATTRIBUTES_KEY) else {
        return None;
    };
    match attrs.get(key) {
        Some(ValueOrContainer::Value(LoroValue::Bool(b))) => Some(b),
        _ => None,
    }
}

fn render_block(
    map: &LoroMap,
    mode: MarkdownExportMode,
    in_table_cell: bool,
    review: &Review<'_>,
) -> Result<Option<Rendered>, CoreError> {
    let block_op = suggestion_block_op(map);
    if mode == MarkdownExportMode::AcceptedBaseline && block_op.is_some_and(BlockOp::is_insertion) {
        return Ok(None);
    }

    let node_name = read_node_name(map)?;
    let mut rendered = match node_name.as_str() {
        "paragraph" | "heading" => {
            let (mut inline, had_source_content) =
                render_inline_children(map, mode, in_table_cell, review)?;
            if mode == MarkdownExportMode::AcceptedBaseline
                && had_source_content
                && inline.text.is_empty()
            {
                return Ok(review.badges.then_some(inline));
            }
            if node_name == "heading" {
                let level = read_attr_i64(map, "level").unwrap_or(1).clamp(1, 6) as usize;
                let hashes = "#".repeat(level);
                inline.collapse_lines(" ");
                let text = inline.text.trim_end();
                let prefix = text.trim_end_matches('#');
                let text = if prefix.len() < text.len()
                    && (prefix.is_empty() || prefix.ends_with([' ', '\t']))
                {
                    format!("{prefix}\\{}", &text[prefix.len()..])
                } else {
                    text.to_owned()
                };
                inline.replace_text(if text.is_empty() {
                    hashes
                } else {
                    format!("{hashes} {text}")
                });
            } else if !in_table_cell {
                inline.replace_text(escape_line_leading_syntax(&inline.text));
            }
            inline
        }
        "footnoteDefinition" => {
            let label = read_attr_string(map, "label").unwrap_or_default();
            let mut body = Rendered::join(
                render_child_blocks(map, mode, in_table_cell, review)?,
                "\n\n",
            );
            body.replace_text(indent_tail(&body.text, &format!("[^{label}]: "), "    "));
            body
        }
        "blockquote" => {
            let mut inner = Rendered::join(
                render_child_blocks(map, mode, in_table_cell, review)?,
                "\n\n",
            );
            inner.replace_text(
                inner
                    .text
                    .split('\n')
                    .map(|line| {
                        if line.is_empty() {
                            ">".to_owned()
                        } else {
                            format!("> {line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            inner
        }
        "bulletList" => render_list(map, ListKind::Bullet, mode, review)?,
        "orderedList" => {
            let start = read_attr_i64(map, "start").unwrap_or(1).max(0) as usize;
            render_list(map, ListKind::Ordered(start), mode, review)?
        }
        "taskList" => {
            let kind = read_attr_i64(map, "start")
                .map_or(ListKind::Bullet, |n| ListKind::Ordered(n.max(0) as usize));
            render_list(map, kind, mode, review)?
        }
        "codeBlock" => match render_code_block(map, mode, review) {
            Some(code) => code,
            None => return Ok(None),
        },
        "table" => render_table(map, mode, review)?,
        "horizontalRule" => Rendered::plain("---".to_owned()),
        _ => Rendered::default(),
    };

    render_block_critic(&mut rendered, block_op, mode);
    annotate_block(map, &mut rendered, review);
    Ok(Some(rendered))
}

fn render_block_critic(rendered: &mut Rendered, op: Option<BlockOp>, mode: MarkdownExportMode) {
    if mode != MarkdownExportMode::CriticMarkup || rendered.text.is_empty() {
        return;
    }
    let (open, close) = match op {
        Some(BlockOp::Delete | BlockOp::Attr) => ("{--", "--}"),
        Some(BlockOp::Insert) => ("{++", "++}"),
        _ => return,
    };
    if !is_fully_wrapped_by(&rendered.text, open, close) {
        rendered.replace_text(format!("{open}{}{close}", rendered.text));
    }
}

fn render_blocks_in_list_from(
    children: &LoroList,
    start_idx: usize,
    mode: MarkdownExportMode,
    in_table_cell: bool,
    review: &Review<'_>,
) -> Result<Vec<(String, Rendered)>, CoreError> {
    let mut out: Vec<(String, Rendered)> = Vec::new();
    for idx in start_idx..children.len() {
        let Some(ValueOrContainer::Container(Container::Map(child_map))) = children.get(idx) else {
            continue;
        };
        let node_name = read_node_name(&child_map)?;
        let op = suggestion_block_op(&child_map);
        let rendered = render_block(&child_map, mode, in_table_cell, review)?;
        let hidden_inline = rendered
            .as_ref()
            .is_some_and(|body| body.text.is_empty() && !body.events.is_empty());
        if hidden_inline
            || (review.badges
                && mode == MarkdownExportMode::AcceptedBaseline
                && op.is_some_and(BlockOp::is_insertion))
        {
            // Hidden suggestions occupy the end of the preceding visible line.
            let mut hidden = rendered.unwrap_or_default();
            if !hidden_inline {
                annotate_block(&child_map, &mut hidden, review);
            }
            if let Some((_, previous)) = out.last_mut() {
                previous.append(hidden);
            } else {
                out.push((String::new(), hidden));
            }
        } else if let Some(rendered) = rendered {
            out.push((node_name, rendered));
        }
    }
    if out.first().is_some_and(|(name, _)| name.is_empty()) && out.len() > 1 {
        let (_, hidden) = out.remove(0);
        out[0].1.events.extend(hidden.events);
    }
    Ok(out)
}

fn render_child_blocks(
    map: &LoroMap,
    mode: MarkdownExportMode,
    in_table_cell: bool,
    review: &Review<'_>,
) -> Result<Vec<Rendered>, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(Vec::new());
    };
    Ok(
        render_blocks_in_list_from(&children, 0, mode, in_table_cell, review)?
            .into_iter()
            .map(|(_, content)| content)
            .collect(),
    )
}

#[derive(Clone, Copy)]
enum ListKind {
    Bullet,
    Ordered(usize),
}

fn indent_tail(text: &str, first: &str, indent: &str) -> String {
    let mut out = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let prefix = if index == 0 { first } else { indent };
        out.push_str(if line.is_empty() {
            prefix.trim_end()
        } else {
            prefix
        });
        out.push_str(line);
    }
    out
}

fn append_indented_list_block(
    out: &mut Rendered,
    node_name: &str,
    mut content: Rendered,
    indent: &str,
) {
    let is_nested_list = matches!(node_name, "bulletList" | "orderedList" | "taskList");
    out.push_str(if is_nested_list { "\n" } else { "\n\n" });
    content.replace_text(indent_tail(&content.text, indent, indent));
    out.append(content);
}

fn render_list(
    map: &LoroMap,
    kind: ListKind,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> Result<Rendered, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(Rendered::default());
    };
    let mut items: Vec<(Rendered, usize)> = Vec::new();
    let mut hidden = Rendered::default();
    let mut ordinal = match kind {
        ListKind::Ordered(start) => start,
        _ => 1,
    };

    for idx in 0..children.len() {
        let Some(ValueOrContainer::Container(Container::Map(item_map))) = children.get(idx) else {
            continue;
        };
        let item_op = suggestion_block_op(&item_map);
        if mode == MarkdownExportMode::AcceptedBaseline
            && item_op.is_some_and(BlockOp::is_insertion)
        {
            if let Some((previous, _)) = items.last_mut() {
                let mut annotation = Rendered::default();
                annotate_block(&item_map, &mut annotation, review);
                previous.append(annotation);
            } else {
                annotate_block(&item_map, &mut hidden, review);
            }
            continue;
        }

        let (mut marker, indent_width) = match kind {
            ListKind::Bullet => ("- ".to_owned(), 2),
            ListKind::Ordered(_) => {
                let marker = format!("{ordinal}. ");
                ordinal += 1;
                let width = marker.len();
                (marker, width)
            }
        };
        if read_node_name(&item_map)? == "taskItem" {
            let checked = read_attr_bool(&item_map, "checked").unwrap_or(false);
            marker.push_str(if checked { "[x] " } else { "[ ] " });
        }

        let mut rendered = render_list_item(&item_map, &marker, indent_width, mode, review)?;
        render_block_critic(&mut rendered, item_op, mode);
        annotate_block(&item_map, &mut rendered, review);
        rendered.events.append(&mut hidden.events);
        items.push((rendered, indent_width));
    }
    hidden.append(Rendered::join(
        items.into_iter().map(|(text, _)| text),
        "\n",
    ));
    Ok(hidden)
}

fn render_list_item(
    map: &LoroMap,
    marker: &str,
    indent_width: usize,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> Result<Rendered, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(Rendered::plain(marker.trim_end().to_owned()));
    };
    let indent = " ".repeat(indent_width);
    let mut children = render_blocks_in_list_from(&children, 0, mode, false, review)?.into_iter();
    let Some((_, mut out)) = children.next() else {
        return Ok(Rendered::plain(marker.trim_end().to_owned()));
    };
    out.replace_text(indent_tail(&out.text, marker, &indent));
    for (child_name, content) in children {
        append_indented_list_block(&mut out, &child_name, content, &indent);
    }
    Ok(out)
}

fn render_code_block(
    map: &LoroMap,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> Option<Rendered> {
    let raw_lang = read_attr_string(map, "language")
        .or_else(|| read_attr_string(map, "lang"))
        .unwrap_or_default();
    let lang: String = raw_lang
        .chars()
        .filter(|&c| c != '\n' && c != '\r' && c != '`')
        .collect();
    let mut code = Rendered::default();
    let mut had_source_content = false;
    if let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) {
        for idx in 0..children.len() {
            if let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(idx) {
                let (chunk, chunk_had_source) = extract_code_block_text(&text, mode, review);
                had_source_content |= chunk_had_source;
                code.append(chunk);
            }
        }
    }
    if mode == MarkdownExportMode::AcceptedBaseline && had_source_content && code.text.is_empty() {
        return review.badges.then_some(code);
    }

    let max_ticks = max_contiguous_char(&code.text, '`');
    let fence = "`".repeat(max_ticks.max(2) + 1);
    let mut out = Rendered::plain(format!("{fence}{}\n", lang.trim()));
    let has_code = !code.text.is_empty();
    out.append(code);
    if has_code {
        out.push_str("\n");
    }
    out.push_str(&fence);
    Some(out)
}

fn extract_code_block_text(
    text: &LoroText,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> (Rendered, bool) {
    let mut pieces = Vec::new();
    let mut rendered = Rendered::default();
    let mut line = 0;
    let had_source =
        collect_loro_text_runs(text, mode, review, &mut pieces, &mut rendered, &mut line);
    let runs: Vec<_> = pieces
        .into_iter()
        .filter_map(|piece| match piece {
            InlinePiece::Text { text, marks } => Some((text, marks)),
            InlinePiece::Raw(_) => None,
        })
        .collect();
    rendered.replace_text(render_review_runs(&runs, review, false, true));
    (rendered, had_source)
}

fn render_table(
    map: &LoroMap,
    mode: MarkdownExportMode,
    review: &Review<'_>,
) -> Result<Rendered, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(row_list))) = map.get(CHILDREN_KEY) else {
        return Ok(Rendered::default());
    };

    let mut row_annotations = Vec::new();
    let mut rows: Vec<Vec<(Rendered, Option<String>)>> = Vec::new();
    for r_idx in 0..row_list.len() {
        let Some(ValueOrContainer::Container(Container::Map(row_map))) = row_list.get(r_idx) else {
            continue;
        };
        if mode == MarkdownExportMode::AcceptedBaseline
            && suggestion_block_op(&row_map).is_some_and(BlockOp::is_insertion)
        {
            continue;
        }

        let mut cells = Vec::new();
        if let Some(ValueOrContainer::Container(Container::List(cell_list))) =
            row_map.get(CHILDREN_KEY)
        {
            for c_idx in 0..cell_list.len() {
                let Some(ValueOrContainer::Container(Container::Map(cell_map))) =
                    cell_list.get(c_idx)
                else {
                    continue;
                };
                if mode == MarkdownExportMode::AcceptedBaseline
                    && suggestion_block_op(&cell_map).is_some_and(BlockOp::is_insertion)
                {
                    continue;
                }
                let align = read_attr_string(&cell_map, "align");
                let mut cell =
                    Rendered::join(render_child_blocks(&cell_map, mode, true, review)?, "<br>");
                cell.collapse_lines("<br>");
                render_block_critic(&mut cell, suggestion_block_op(&cell_map), mode);
                annotate_block(&cell_map, &mut cell, review);
                cells.push((cell, align));
            }
        }
        let mut annotation = Rendered::default();
        annotate_block(&row_map, &mut annotation, review);
        row_annotations.push(annotation.events);
        rows.push(cells);
    }

    if rows.is_empty() {
        return Ok(Rendered::default());
    }

    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
    if col_count == 0 {
        return Ok(Rendered::default());
    }

    // Determine column alignment from the first row (falling back to any row defining alignment).
    let mut col_aligns: Vec<Option<String>> = vec![None; col_count];
    for (col_idx, slot) in col_aligns.iter_mut().enumerate() {
        for row in &rows {
            if let Some((_, Some(align))) = row.get(col_idx) {
                *slot = Some(align.clone());
                break;
            }
        }
    }

    let format_row = |cells: Vec<(Rendered, Option<String>)>| -> Rendered {
        let mut line = Rendered::plain("|".to_owned());
        let cell_count = cells.len();
        for (cell, _) in cells {
            line.push_str(" ");
            line.append(cell);
            line.push_str(" |");
        }
        for _ in cell_count..col_count {
            line.push_str("  |");
        }
        line
    };

    let mut rows = rows
        .into_iter()
        .zip(row_annotations)
        .map(|(cells, events)| {
            let mut line = format_row(cells);
            line.events.extend(events);
            line
        });
    let mut out = rows.next().unwrap();
    let mut sep = String::from("|");
    for align in &col_aligns {
        let marker = match align.as_deref() {
            Some("left") => ":---",
            Some("center") => ":---:",
            Some("right") => "---:",
            _ => "---",
        };
        sep.push(' ');
        sep.push_str(marker);
        sep.push_str(" |");
    }
    out.push_str("\n");
    out.push_str(&sep);
    for row in rows {
        out.push_str("\n");
        out.append(row);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkAttr {
    href: String,
    title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CriticState {
    None,
    Insert(Option<String>),
    Delete(Option<String>),
    InsertAndDelete,
}

fn critic_state_from_ids(ins_ids: &[&str], del_ids: &[&str]) -> CriticState {
    match (ins_ids.len(), del_ids.len()) {
        (0, 0) => CriticState::None,
        (1, 0) => CriticState::Insert(Some(ins_ids[0].to_owned())),
        (_, 0) => CriticState::Insert(None),
        (0, 1) => CriticState::Delete(Some(del_ids[0].to_owned())),
        (0, _) => CriticState::Delete(None),
        (_, _) => CriticState::InsertAndDelete,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EffectiveMarks {
    critic: CriticState,
    formats: BTreeSet<String>,
    escape_critic: bool,
    comments: Vec<usize>,
    link: Option<LinkAttr>,
    strike: bool,
    bold: bool,
    italic: bool,
    code: bool,
}

impl Default for EffectiveMarks {
    fn default() -> Self {
        Self {
            critic: CriticState::None,
            formats: BTreeSet::new(),
            escape_critic: false,
            comments: Vec::new(),
            link: None,
            strike: false,
            bold: false,
            italic: false,
            code: false,
        }
    }
}

#[derive(Debug, Clone)]
enum InlinePiece {
    Text { text: String, marks: EffectiveMarks },
    Raw(String),
}

fn render_inline_children(
    map: &LoroMap,
    mode: MarkdownExportMode,
    in_table_cell: bool,
    review: &Review<'_>,
) -> Result<(Rendered, bool), CoreError> {
    let mut rendered = Rendered::default();
    let mut had_source_content = false;
    let mut pieces = Vec::new();
    let mut line = 0;
    if let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) {
        for idx in 0..children.len() {
            match children.get(idx) {
                Some(ValueOrContainer::Container(Container::Text(text))) => {
                    had_source_content |= collect_loro_text_runs(
                        &text,
                        mode,
                        review,
                        &mut pieces,
                        &mut rendered,
                        &mut line,
                    );
                }
                Some(ValueOrContainer::Container(Container::Map(child_map))) => {
                    let name = read_node_name(&child_map)?;
                    had_source_content = true;
                    let op = suggestion_block_op(&child_map);
                    let first_event = rendered.events.len();
                    annotate_block(&child_map, &mut rendered, review);
                    for (offset, _, _) in &mut rendered.events[first_event..] {
                        *offset = line;
                    }
                    if mode == MarkdownExportMode::AcceptedBaseline
                        && op.is_some_and(BlockOp::is_insertion)
                    {
                        continue;
                    }
                    let raw = match name.as_str() {
                        "hardBreak" if in_table_cell => "<br>".to_owned(),
                        "hardBreak" => "  \n".to_owned(),
                        "footnoteReference" => format!(
                            "[^{}]",
                            read_attr_string(&child_map, "label").unwrap_or_default()
                        ),
                        "image" => image_markdown(&child_map, in_table_cell),
                        _ => unreachable!("validated inline node"),
                    };
                    let mut atom = Rendered::plain(raw);
                    render_block_critic(&mut atom, op, mode);
                    line += atom.breaks;
                    pieces.push(InlinePiece::Raw(atom.text));
                }
                _ => unreachable!("validated inline container"),
            }
        }
    }

    let mut text = String::new();
    let mut runs = Vec::new();
    for piece in pieces {
        match piece {
            InlinePiece::Raw(raw) => {
                text.push_str(&render_review_runs(&runs, review, in_table_cell, false));
                runs.clear();
                text.push_str(&raw);
            }
            InlinePiece::Text { text, marks } => runs.push((text, marks)),
        }
    }
    text.push_str(&render_review_runs(&runs, review, in_table_cell, false));
    rendered.replace_text(text);
    Ok((rendered, had_source_content))
}

fn collect_loro_text_runs(
    text: &LoroText,
    mode: MarkdownExportMode,
    review: &Review<'_>,
    out: &mut Vec<InlinePiece>,
    rendered: &mut Rendered,
    line: &mut usize,
) -> bool {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        unreachable!("Loro rich text is a list of runs");
    };
    let comments = if review.by_container.is_empty() {
        &[][..]
    } else {
        review
            .by_container
            .get(text.id().to_string().as_str())
            .map_or(&[][..], Vec::as_slice)
    };
    let mut utf16 = 0;
    let mut had_source_content = false;
    for run in runs.iter() {
        let LoroValue::Map(run_map) = run else {
            unreachable!()
        };
        let LoroValue::String(text_str) = &run_map["insert"] else {
            unreachable!()
        };
        if text_str.is_empty() {
            continue;
        }
        had_source_content = true;
        let mut marks = EffectiveMarks::default();
        let mut ins_ids = Vec::new();
        let mut del_ids = Vec::new();
        let mut format_ids = Vec::new();

        if let Some(LoroValue::Map(attrs_map)) = run_map.get("attributes") {
            for (key, val) in attrs_map.iter() {
                if matches!(val, LoroValue::Null | LoroValue::Bool(false)) {
                    continue;
                }
                if let Some(id) = key.strip_prefix("suggestionInsert:") {
                    ins_ids.push(id);
                } else if let Some(id) = key.strip_prefix("suggestionDelete:") {
                    del_ids.push(id);
                } else if let Some((id, mark)) = key
                    .strip_prefix("suggestionFormat:")
                    .and_then(|key| key.split_once(':'))
                {
                    format_ids.push(id);
                    if mode == MarkdownExportMode::CriticMarkup {
                        marks.formats.insert(crate::resolution::format_change(
                            mark,
                            attrs_map.get(mark),
                            val,
                        ));
                    }
                } else {
                    match key.as_str() {
                        "bold" => marks.bold = true,
                        "italic" => marks.italic = true,
                        "strike" => marks.strike = true,
                        "code" => marks.code = true,
                        "link" => {
                            if let LoroValue::Map(link_map) = val {
                                let href = match link_map.get("href") {
                                    Some(LoroValue::String(h)) => h.to_string(),
                                    _ => String::new(),
                                };
                                let title = match link_map.get("title") {
                                    Some(LoroValue::String(t)) if !t.is_empty() => {
                                        Some(t.to_string())
                                    }
                                    _ => None,
                                };
                                marks.link = Some(LinkAttr { href, title });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        let hidden = mode == MarkdownExportMode::AcceptedBaseline && !ins_ids.is_empty();
        let raw = text_str.as_str();
        let breaks = if hidden { 0 } else { line_breaks(raw) };
        if review.badges {
            let last_line = breaks - usize::from(!hidden && raw.ends_with('\n'));
            for id in ins_ids.iter().chain(&del_ids).chain(&format_ids) {
                for offset in 0..=last_line {
                    rendered.events.push((
                        *line + offset,
                        LineBadgeKind::Suggestion,
                        (*id).to_owned(),
                    ));
                }
            }
        }
        if mode == MarkdownExportMode::CriticMarkup {
            marks.critic = critic_state_from_ids(&ins_ids, &del_ids);
            marks.escape_critic = true;
        }
        if comments.is_empty() {
            if !hidden {
                out.push(InlinePiece::Text {
                    text: raw.to_owned(),
                    marks,
                });
            }
        } else {
            let mut start = 0;
            let mut active = Vec::new();
            let mut chunk_line = *line;
            for (byte, ch) in raw.char_indices() {
                let end = utf16 + ch.len_utf16();
                let covering: Vec<_> = comments
                    .iter()
                    .copied()
                    .filter(|&index| {
                        let comment = &review.comments[index];
                        comment.start_utf16 < end && utf16 < comment.end_utf16
                    })
                    .collect();
                if active != covering {
                    if !hidden && mode == MarkdownExportMode::CriticMarkup && start < byte {
                        marks.comments = active;
                        out.push(InlinePiece::Text {
                            text: raw[start..byte].to_owned(),
                            marks: marks.clone(),
                        });
                    }
                    active = covering;
                    start = byte;
                }
                for &index in &active {
                    let id = &review.comments[index].comment_id;
                    if !rendered.events.last().is_some_and(|(line, kind, last_id)| {
                        *line == chunk_line && *kind == LineBadgeKind::Comment && last_id == id
                    }) {
                        rendered
                            .events
                            .push((chunk_line, LineBadgeKind::Comment, id.clone()));
                    }
                }
                utf16 = end;
                chunk_line += usize::from(!hidden && ch == '\n');
            }
            if !hidden {
                if mode == MarkdownExportMode::CriticMarkup {
                    marks.comments = active;
                    out.push(InlinePiece::Text {
                        text: raw[start..].to_owned(),
                        marks,
                    });
                } else {
                    out.push(InlinePiece::Text {
                        text: raw.to_owned(),
                        marks,
                    });
                }
            }
        }
        *line += breaks;
    }
    had_source_content
}

fn render_review_runs(
    runs: &[(String, EffectiveMarks)],
    review: &Review<'_>,
    in_table_cell: bool,
    literal: bool,
) -> String {
    let mut out = String::new();
    let groups = runs.chunk_by(|(_, a), (_, b)| a.comments == b.comments);
    let mut last_group = HashMap::new();
    for (i, group) in groups.clone().enumerate() {
        for &index in &group[0].1.comments {
            last_group.insert(index, i);
        }
    }
    for (i, group) in groups.enumerate() {
        let comments = &group[0].1.comments;
        for _ in comments {
            out.push_str("{==");
        }
        out.push_str(&render_text_runs_at_level(group, 0, in_table_cell, literal));
        for &index in comments.iter().rev() {
            out.push_str("==}");
            if last_group.get(&index) == Some(&i) {
                let comment = &review.comments[index];
                let note = format!("{}: {}", comment.author_name, comment.body_preview)
                    .replace(['\n', '\r'], " ");
                let note = escape_critic_braces(&escape_plain_text(&note, in_table_cell));
                out.push_str(&format!("{{>>{note}<<}}"));
            }
        }
    }
    out
}

fn append_format_notes(out: &mut String, marks: &EffectiveMarks, in_table_cell: bool) {
    for change in &marks.formats {
        let note = escape_critic_braces(&change.replace(['\r', '\n'], " ").replace("<<", "\\<\\<"));
        let note = if in_table_cell {
            note.replace('|', "\\|")
        } else {
            note
        };
        out.push_str(&format!("{{>>Format: {note}<<}}"));
    }
}

/// Canonical nesting order from outermost to innermost:
/// 0: critic (CriticMarkup mode)
/// 1: link
/// 2: strike
/// 3: bold
/// 4: italic
/// 5: code (leaf)
fn render_text_runs_at_level(
    runs: &[(String, EffectiveMarks)],
    level: usize,
    in_table_cell: bool,
    literal: bool,
) -> String {
    if runs.is_empty() {
        return String::new();
    }

    match level {
        0 => {
            let mut segments = runs
                .chunk_by(|(_, a), (_, b)| a.critic == b.critic && a.formats == b.formats)
                .peekable();
            let mut out = String::new();
            while let Some(group) = segments.next() {
                let marks = &group[0].1;
                let inner = render_text_runs_at_level(group, 1, in_table_cell, literal);
                if let CriticState::Delete(Some(id)) = &marks.critic {
                    if let Some(insert) = segments.next_if(|next| matches!(&next[0].1.critic, CriticState::Insert(Some(other)) if id == other)) {
                        let replacement = render_text_runs_at_level(insert, 1, in_table_cell, literal);
                        out.push_str(&format!("{{~~{inner}~>{replacement}~~}}"));
                        append_format_notes(&mut out, marks, in_table_cell);
                        append_format_notes(&mut out, &insert[0].1, in_table_cell);
                        continue;
                    }
                }
                match &marks.critic {
                    CriticState::None => out.push_str(&inner),
                    CriticState::Insert(_) => {
                        out.push_str("{++");
                        out.push_str(&inner);
                        out.push_str("++}");
                    }
                    CriticState::Delete(_) => {
                        out.push_str("{--");
                        out.push_str(&inner);
                        out.push_str("--}");
                    }
                    CriticState::InsertAndDelete => {
                        out.push_str("{++{--");
                        out.push_str(&inner);
                        out.push_str("--}++}");
                    }
                }
                append_format_notes(&mut out, marks, in_table_cell);
            }
            out
        }
        _ if literal => runs.iter().map(|(text, _)| text.as_str()).collect(),
        1 => {
            let mut out = String::new();
            let mut i = 0;
            while i < runs.len() {
                let link = runs[i].1.link.clone();
                let start = i;
                while i < runs.len() && runs[i].1.link == link {
                    i += 1;
                }
                let inner = render_text_runs_at_level(&runs[start..i], 2, in_table_cell, false);
                if let Some(link_attr) = link {
                    out.push_str(&render_link(&inner, &link_attr, in_table_cell));
                } else {
                    out.push_str(&inner);
                }
            }
            out
        }
        2 => render_delimited_level(runs, level, in_table_cell, |m| m.strike, "~~"),
        3 => render_delimited_level(runs, level, in_table_cell, |m| m.bold, "**"),
        4 => render_delimited_level(runs, level, in_table_cell, |m| m.italic, "*"),
        _ => {
            let mut out = String::new();
            let mut i = 0;
            while i < runs.len() {
                let is_code = runs[i].1.code;
                let start = i;
                while i < runs.len() && runs[i].1.code == is_code {
                    i += 1;
                }
                let mut combined = String::new();
                for (text, _) in &runs[start..i] {
                    combined.push_str(text);
                }
                if is_code {
                    out.push_str(&render_inline_code(&combined, in_table_cell));
                } else {
                    let escaped = escape_plain_text(&combined, in_table_cell);
                    if runs[start].1.escape_critic {
                        out.push_str(&escape_critic_braces(&escaped));
                    } else {
                        out.push_str(&escaped);
                    }
                }
            }
            out
        }
    }
}

fn render_delimited_level(
    runs: &[(String, EffectiveMarks)],
    level: usize,
    in_table_cell: bool,
    pred: fn(&EffectiveMarks) -> bool,
    delim: &str,
) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < runs.len() {
        let active = pred(&runs[i].1);
        let start = i;
        while i < runs.len() && pred(&runs[i].1) == active {
            i += 1;
        }
        let inner = render_text_runs_at_level(&runs[start..i], level + 1, in_table_cell, false);
        if active {
            out.push_str(&wrap_with_whitespace_outside(&inner, delim));
        } else {
            out.push_str(&inner);
        }
    }
    out
}

/// Moves leading/trailing whitespace outside emphasis delimiters (`**`, `*`, `~~`)
/// so CommonMark flanking rules always parse the emphasis cleanly.
fn wrap_with_whitespace_outside(text: &str, delim: &str) -> String {
    let trimmed_start = text.trim_start_matches(|c: char| c.is_whitespace());
    let leading = &text[..text.len() - trimmed_start.len()];
    let core = trimmed_start.trim_end_matches(|c: char| c.is_whitespace());
    let trailing = &trimmed_start[core.len()..];

    if core.is_empty() {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len() + delim.len() * 2);
    out.push_str(leading);
    out.push_str(delim);
    out.push_str(core);
    out.push_str(delim);
    out.push_str(trailing);
    out
}

fn escape_critic_braces(input: &str) -> String {
    input.replace('{', "\\{").replace('}', "\\}")
}

pub(crate) fn project_baseline_block(map: &LoroMap) -> Result<Option<String>, CoreError> {
    Ok(render_block(
        map,
        MarkdownExportMode::AcceptedBaseline,
        false,
        &Review::default(),
    )?
    .map(|rendered| rendered.text))
}

pub(crate) const MAX_WIKI_SLUG_LEN: usize = 128;

pub(crate) fn is_slug_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

pub(crate) fn wiki_link_prefix(text: &str) -> Option<&str> {
    let body = text.strip_prefix("[[")?;
    let len = body
        .bytes()
        .take(MAX_WIKI_SLUG_LEN)
        .take_while(|&b| is_slug_byte(b))
        .count();
    if len == 0 {
        return None;
    }
    let suffix = body[len..].strip_prefix("]]")?;
    // A following destination can turn the entire token into a GFM link.
    if suffix.starts_with('(') {
        return None;
    }
    Some(&text[..len + 4])
}

fn escape_plain_text(input: &str, in_table_cell: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while !chars.as_str().is_empty() {
        if let Some(link) = wiki_link_prefix(chars.as_str()) {
            out.push_str(link);
            chars = chars.as_str()[link.len()..].chars();
            continue;
        }
        let c = chars.next().unwrap();
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '<' | '>' | '&'
        ) || (in_table_cell && c == '|')
        {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn escape_single_line_leading_syntax(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && bytes[idx] == b' ' {
        idx += 1;
    }
    if idx >= bytes.len() {
        return line.to_owned();
    }

    if matches!(bytes[idx], b'#' | b'-' | b'+')
        || (bytes[idx] == b'=' && line[idx..].trim_end().bytes().all(|b| b == b'='))
    {
        let mut out = String::with_capacity(line.len() + 1);
        out.push_str(&line[..idx]);
        out.push('\\');
        out.push_str(&line[idx..]);
        return out;
    }

    if bytes[idx].is_ascii_digit() {
        let mut digit_end = idx;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        if digit_end < bytes.len() && matches!(bytes[digit_end], b'.' | b')') {
            let after_punct = line[digit_end + 1..].chars().next();
            if after_punct.is_none() || after_punct.is_some_and(char::is_whitespace) {
                let mut out = String::with_capacity(line.len() + 1);
                out.push_str(&line[..digit_end]);
                out.push('\\');
                out.push_str(&line[digit_end..]);
                return out;
            }
        }
    }

    line.to_owned()
}

fn escape_line_leading_syntax(text: &str) -> String {
    if !text.contains('\n') {
        return escape_single_line_leading_syntax(text);
    }
    text.split('\n')
        .map(escape_single_line_leading_syntax)
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_fully_wrapped_by(s: &str, open: &str, close: &str) -> bool {
    if !s.starts_with(open) || !s.ends_with(close) || s.len() < open.len() + close.len() {
        return false;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < s.len() {
        if s[i..].starts_with(open) {
            depth += 1;
            i += open.len();
        } else if s[i..].starts_with(close) {
            if depth == 0 {
                return false;
            }
            depth -= 1;
            i += close.len();
            if depth == 0 {
                return i == s.len();
            }
        } else {
            let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    false
}

fn render_inline_code(code: &str, in_table_cell: bool) -> String {
    let content = if in_table_cell {
        escape_table_pipes(code)
    } else {
        code.to_owned()
    };

    let max_ticks = max_contiguous_char(&content, '`');
    let delim = "`".repeat(max_ticks + 1);
    let needs_pad = content.starts_with('`')
        || content.ends_with('`')
        || (content.starts_with(' ')
            && content.ends_with(' ')
            && content.chars().any(|c| c != ' '));

    if needs_pad {
        format!("{delim} {content} {delim}")
    } else {
        format!("{delim}{content}{delim}")
    }
}

fn render_link(label: &str, link: &LinkAttr, in_table_cell: bool) -> String {
    let dest = format_destination(&link.href, in_table_cell);
    match &link.title {
        Some(title) if !title.is_empty() => {
            let escaped_title = escape_title(title, in_table_cell);
            format!("[{label}]({dest} \"{escaped_title}\")")
        }
        _ => format!("[{label}]({dest})"),
    }
}

pub(crate) fn image_markdown(map: &LoroMap, in_table_cell: bool) -> String {
    let src = read_attr_string(map, "src").unwrap_or_default();
    let alt = read_attr_string(map, "alt").unwrap_or_default();
    let title = read_attr_string(map, "title");
    let image = render_image(&src, &alt, title.as_deref(), in_table_cell);
    if let Some(href) = read_attr_string(map, "href") {
        render_link(
            &image,
            &LinkAttr {
                href,
                title: read_attr_string(map, "linkTitle"),
            },
            in_table_cell,
        )
    } else {
        image
    }
}

fn render_image(src: &str, alt: &str, title: Option<&str>, in_table_cell: bool) -> String {
    let escaped_alt = escape_plain_text(alt, in_table_cell);
    let dest = format_destination(src, in_table_cell);
    match title {
        Some(t) if !t.is_empty() => {
            let escaped_title = escape_title(t, in_table_cell);
            format!("![{escaped_alt}]({dest} \"{escaped_title}\")")
        }
        _ => format!("![{escaped_alt}]({dest})"),
    }
}

fn percent_encode_char(out: &mut String, c: char) {
    use std::fmt::Write as _;
    let mut buf = [0u8; 4];
    for byte in c.encode_utf8(&mut buf).as_bytes() {
        let _ = write!(out, "%{byte:02X}");
    }
}

fn format_destination(raw: &str, in_table_cell: bool) -> String {
    let cleaned: String = raw.chars().filter(|&c| c != '\r' && c != '\n').collect();
    if cleaned.contains(['<', '>']) {
        let mut encoded = String::with_capacity(cleaned.len() + 2);
        encoded.push('<');
        for c in cleaned.chars() {
            if c.is_whitespace()
                || matches!(c, '<' | '>' | '\\' | '(' | ')')
                || (in_table_cell && c == '|')
            {
                percent_encode_char(&mut encoded, c);
            } else {
                encoded.push(c);
            }
        }
        encoded.push('>');
        encoded
    } else {
        let escaped = cleaned.replace('\\', "\\\\").replace('&', "\\&");
        let escaped = if in_table_cell {
            escape_table_pipes(&escaped)
        } else {
            escaped
        };
        if cleaned.contains(['(', ')']) || cleaned.chars().any(char::is_whitespace) {
            format!("<{escaped}>")
        } else {
            escaped
        }
    }
}

fn escape_title(title: &str, in_table_cell: bool) -> String {
    let mut out = String::with_capacity(title.len());
    for c in title.chars() {
        if c == '\r' || c == '\n' {
            continue;
        }
        if matches!(c, '\\' | '"' | '&') || (in_table_cell && c == '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn escape_table_pipes(input: &str) -> String {
    input.replace('|', "\\|")
}

fn max_contiguous_char(s: &str, target: char) -> usize {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for c in s.chars() {
        if c == target {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    max_run
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::{import_prosemirror_json, init_empty_doc};

    fn doc_from_pm(val: serde_json::Value) -> LoroDoc {
        let doc = LoroDoc::new();
        import_prosemirror_json(&doc, &serde_json::to_vec(&val).unwrap()).unwrap();
        doc
    }

    #[test]
    fn wiki_link_prefix_accepts_slug_links_and_rejects_lookalikes() {
        assert_eq!(wiki_link_prefix("[[note]]"), Some("[[note]]"));
        assert_eq!(
            wiki_link_prefix("[[my-note_2]] tail"),
            Some("[[my-note_2]]")
        );
        assert_eq!(wiki_link_prefix("[[0]]"), Some("[[0]]"));
        assert_eq!(wiki_link_prefix("no link"), None);
        assert_eq!(wiki_link_prefix("[single]"), None);
        assert_eq!(wiki_link_prefix("[[]]"), None);
        assert_eq!(wiki_link_prefix("[[a b]]"), None);
        assert_eq!(wiki_link_prefix("[[a.b]]"), None);
        assert_eq!(wiki_link_prefix("[[note]"), None);
        assert_eq!(wiki_link_prefix("[[note]](url)"), None);
        let at_limit = format!("[[{}]]", "a".repeat(MAX_WIKI_SLUG_LEN));
        assert_eq!(wiki_link_prefix(&at_limit), Some(at_limit.as_str()));
        let over_limit = format!("[[{}]]", "a".repeat(MAX_WIKI_SLUG_LEN + 1));
        assert_eq!(wiki_link_prefix(&over_limit), None);
    }

    #[test]
    fn empty_initialized_doc_projects_to_empty_string() {
        let doc = LoroDoc::new();
        init_empty_doc(&doc).unwrap();
        let projected = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline).unwrap();
        assert_eq!(projected.markdown, "");
    }

    #[test]
    fn projects_headings_paragraphs_blockquote_hr_image_and_hard_break() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 1 },
                    "content": [{ "type": "text", "text": "RFC-012: Storage Engine" }]
                },
                {
                    "type": "heading",
                    "attrs": { "level": 3 },
                    "content": [{ "type": "text", "text": "Design Goals" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Line one" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "Line two with " },
                        {
                            "type": "image",
                            "attrs": {
                                "src": "/api/v1/attachments/arch.png",
                                "alt": "Architecture diagram",
                                "title": "Paraph v1"
                            }
                        }
                    ]
                },
                {
                    "type": "blockquote",
                    "content": [
                        {
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Keep Markdown lossless." }]
                        },
                        {
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Never break Git workflows." }]
                        }
                    ]
                },
                { "type": "horizontalRule" }
            ]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                "# RFC-012: Storage Engine\n\n",
                "### Design Goals\n\n",
                "Line one  \n",
                "Line two with ![Architecture diagram](/api/v1/attachments/arch.png \"Paraph v1\")\n\n",
                "> Keep Markdown lossless.\n",
                ">\n",
                "> Never break Git workflows.\n\n",
                "---"
            )
        );
    }

    #[test]
    fn projects_nested_bullet_ordered_and_task_lists() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "bulletList",
                    "content": [
                        {
                            "type": "listItem",
                            "content": [
                                { "type": "paragraph", "content": [{ "type": "text", "text": "Top bullet" }] },
                                {
                                    "type": "orderedList",
                                    "attrs": { "start": 3 },
                                    "content": [
                                        {
                                            "type": "listItem",
                                            "content": [
                                                { "type": "paragraph", "content": [{ "type": "text", "text": "Third item" }] }
                                            ]
                                        },
                                        {
                                            "type": "listItem",
                                            "content": [
                                                { "type": "paragraph", "content": [{ "type": "text", "text": "Fourth item" }] }
                                            ]
                                        }
                                    ]
                                }
                            ]
                        }
                    ]
                },
                {
                    "type": "taskList",
                    "content": [
                        {
                            "type": "taskItem",
                            "attrs": { "checked": false },
                            "content": [
                                { "type": "paragraph", "content": [{ "type": "text", "text": "Parent task" }] },
                                {
                                    "type": "taskList",
                                    "content": [
                                        {
                                            "type": "taskItem",
                                            "attrs": { "checked": true },
                                            "content": [
                                                { "type": "paragraph", "content": [{ "type": "text", "text": "Nested done task" }] }
                                            ]
                                        }
                                    ]
                                }
                            ]
                        }
                    ]
                }
            ]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                "- Top bullet\n",
                "  3. Third item\n",
                "  4. Fourth item\n\n",
                "- [ ] Parent task\n",
                "  - [x] Nested done task"
            )
        );
    }

    #[test]
    fn projects_code_block_with_dynamic_backtick_fence_and_inline_code_escaping() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "codeBlock",
                    "attrs": { "language": "markdown" },
                    "content": [{
                        "type": "text",
                        "text": "```rust\nfn main() {}\n```"
                    }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Use " },
                        {
                            "type": "text",
                            "text": "`nested` ticks",
                            "marks": [{ "type": "code" }]
                        },
                        { "type": "text", "text": " safely." }
                    ]
                }
            ]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                "````markdown\n",
                "```rust\n",
                "fn main() {}\n",
                "```\n",
                "````\n\n",
                "Use `` `nested` ticks `` safely."
            )
        );
    }

    #[test]
    fn projects_gfm_table_with_alignment_and_escaped_pipes() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [{
                "type": "table",
                "content": [
                    {
                        "type": "tableRow",
                        "content": [
                            {
                                "type": "tableHeader",
                                "attrs": { "align": "left" },
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Engine" }] }]
                            },
                            {
                                "type": "tableHeader",
                                "attrs": { "align": "center" },
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Mode" }] }]
                            },
                            {
                                "type": "tableHeader",
                                "attrs": { "align": "right" },
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Notes" }] }]
                            },
                            {
                                "type": "tableHeader",
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Default" }] }]
                            }
                        ]
                    },
                    {
                        "type": "tableRow",
                        "content": [
                            {
                                "type": "tableCell",
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "SQLite" }] }]
                            },
                            {
                                "type": "tableCell",
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "WAL | FTS5" }] }]
                            },
                            {
                                "type": "tableCell",
                                "content": [{
                                    "type": "paragraph",
                                    "content": [{
                                        "type": "text",
                                        "text": "a | b",
                                        "marks": [{ "type": "code" }]
                                    }]
                                }]
                            },
                            {
                                "type": "tableCell",
                                "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "yes" }] }]
                            }
                        ]
                    }
                ]
            }]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                "| Engine | Mode | Notes | Default |\n",
                "| :--- | :---: | ---: | --- |\n",
                "| SQLite | WAL \\| FTS5 | `a \\| b` | yes |"
            )
        );
    }

    #[test]
    fn projects_combined_and_nested_content_marks_cleanly() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "Read " },
                    {
                        "type": "text",
                        "text": "bold ",
                        "marks": [
                            { "type": "link", "attrs": { "href": "https://example.com/rfc", "title": "RFC" } },
                            { "type": "bold" }
                        ]
                    },
                    {
                        "type": "text",
                        "text": "and italic",
                        "marks": [
                            { "type": "link", "attrs": { "href": "https://example.com/rfc", "title": "RFC" } },
                            { "type": "bold" },
                            { "type": "italic" }
                        ]
                    },
                    { "type": "text", "text": " or " },
                    {
                        "type": "text",
                        "text": "struck",
                        "marks": [{ "type": "strike" }, { "type": "bold" }]
                    }
                ]
            }]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            "Read [**bold *and italic***](https://example.com/rfc \"RFC\") or ~~**struck**~~"
        );
    }

    #[test]
    fn accepted_baseline_filters_suggestions_and_critic_markup_preserves_them() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Standardize on Postgres " },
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
                        },
                        {
                            "type": "text",
                            "text": " today.",
                            "marks": [{
                                "type": "suggestionFormat",
                                "attrs": {
                                    "id": "sug_2",
                                    "authorId": "u:bob",
                                    "authorName": "Bob",
                                    "markType": "bold",
                                    "op": "add"
                                }
                            }]
                        }
                    ]
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_blk_ins",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "insert"
                        }
                    },
                    "content": [{
                        "type": "text",
                        "text": "Unaccepted inserted paragraph",
                        "marks": [{
                            "type": "suggestionInsert",
                            "attrs": { "id": "sug_blk_ins", "authorId": "u:bob", "authorName": "Bob" }
                        }]
                    }]
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_blk_split",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "split"
                        }
                    },
                    "content": [{ "type": "text", "text": "Unaccepted split block" }]
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_blk_del",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "delete"
                        }
                    },
                    "content": [{ "type": "text", "text": "Proposed deleted baseline block" }]
                }
            ]
        }));

        let baseline = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            baseline,
            "Standardize on Postgres 14 today.\n\nProposed deleted baseline block"
        );

        let critic = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
            .unwrap()
            .markdown;
        assert!(critic.contains("Standardize on Postgres {~~14~>16~~} today."));
        assert!(critic.contains("{++Unaccepted inserted paragraph++}"));
        assert!(critic.contains("{--Proposed deleted baseline block--}"));
    }

    #[test]
    fn round_trips_wiki_links_as_plain_markdown() {
        for (source, expected) in [
            ("[[slug]]", "[[slug]]"),
            ("[[slug]]: details", "[[slug]]: details"),
            ("See [[ABC_12-x]][[next]].", "See [[ABC_12-x]][[next]]."),
            ("[[_foo_]] [[__b__]]", "[[_foo_]] [[__b__]]"),
            (r"\[\[x\]\]", "[[x]]"),
            ("`[[_code_]]`", "`[[_code_]]`"),
            ("```md\n[[_code_]]\n```", "```md\n[[_code_]]\n```"),
        ] {
            let blocks = crate::parse_markdown_to_blocks(source).unwrap();
            let doc = doc_from_pm(json!({"type":"doc", "content": blocks}));
            assert_eq!(
                project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
                    .unwrap()
                    .markdown,
                expected
            );
        }
    }

    #[test]
    fn escapes_ambiguous_or_malformed_wiki_links() {
        let text = "[label](url) [label][ref] [[bad slug]] [[]] [[x]](url) [y]: /ref";
        assert_eq!(
            escape_plain_text(text, false),
            r"\[label\](url) \[label\]\[ref\] \[\[bad slug\]\] \[\[\]\] \[\[x\]\](url) \[y\]: /ref"
        );
        let long = format!("[[{}]]", "x".repeat(129));
        assert!(escape_plain_text(&long, false).starts_with(r"\[\["));
    }

    #[test]
    fn exports_suggested_wiki_link_in_critic_markup() {
        let doc = doc_from_pm(
            json!({"type":"doc", "content":[{"type":"paragraph","content":[{
                "type":"text","text":"[[wiki_target]]","marks":[{"type":"suggestionInsert",
                "attrs":{"id":"sug_1","authorId":"u:bob","authorName":"Bob"}}]
            }]}]}),
        );
        assert_eq!(
            project_markdown(&doc, MarkdownExportMode::CriticMarkup)
                .unwrap()
                .markdown,
            "{++[[wiki_target]]++}"
        );
    }

    #[test]
    fn escapes_plain_text_delimiters_raw_html_and_block_leading_syntax() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [{
                        "type": "text",
                        "text": r"Literal \ `code` *star* _under_ ~tilde~ [brackets] <script>alert(1)</script>"
                    }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "# not a heading" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "- not a bullet" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "+ also not a bullet" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "1. not an ordered list" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "12) not a paren list" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "---" },
                        { "type": "hardBreak" },
                        { "type": "text", "text": "3.14 stays numeric" }
                    ]
                }
            ]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                r"Literal \\ \`code\` \*star\* \_under\_ \~tilde\~ \[brackets\] \<script\>alert(1)\</script\>",
                "\n\n",
                "\\# not a heading  \n",
                "\\- not a bullet  \n",
                "\\+ also not a bullet  \n",
                "1\\. not an ordered list  \n",
                "12\\) not a paren list  \n",
                "\\---  \n",
                "3.14 stays numeric"
            )
        );
    }

    #[test]
    fn escapes_table_backslash_pipe_link_code_spans_image_alt_and_destinations() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "table",
                    "content": [
                        {
                            "type": "tableRow",
                            "content": [
                                {
                                    "type": "tableHeader",
                                    "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Plain" }] }]
                                },
                                {
                                    "type": "tableHeader",
                                    "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Code" }] }]
                                }
                            ]
                        },
                        {
                            "type": "tableRow",
                            "content": [
                                {
                                    "type": "tableCell",
                                    "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": r"a\|b" }] }]
                                },
                                {
                                    "type": "tableCell",
                                    "content": [{
                                        "type": "paragraph",
                                        "content": [{
                                            "type": "text",
                                            "text": "x | y",
                                            "marks": [{ "type": "code" }]
                                        }]
                                    }]
                                }
                            ]
                        }
                    ]
                },
                {
                    "type": "paragraph",
                    "content": [
                        {
                            "type": "text",
                            "text": "arr[0]",
                            "marks": [
                                { "type": "code" },
                                {
                                    "type": "link",
                                    "attrs": { "href": "https://example.com/a b>(c)\\\r\n" }
                                }
                            ]
                        },
                        { "type": "text", "text": " and " },
                        {
                            "type": "text",
                            "text": "plain[1]",
                            "marks": [{
                                "type": "link",
                                "attrs": { "href": "https://example.com/plain" }
                            }]
                        },
                        { "type": "text", "text": " " },
                        {
                            "type": "image",
                            "attrs": {
                                "src": "https://example.com/img (1)>x\\\n.png",
                                "alt": r"a\b[c]d"
                            }
                        }
                    ]
                }
            ]
        }));

        let out = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(
            out,
            concat!(
                "| Plain | Code |\n",
                "| --- | --- |\n",
                "| a\\\\\\|b | `x \\| y` |\n\n",
                "[`arr[0]`](<https://example.com/a%20b%3E%28c%29%5C>) and [plain\\[1\\]](https://example.com/plain) ",
                "![a\\\\b\\[c\\]d](<https://example.com/img%20%281%29%3Ex%5C.png>)"
            )
        );
    }

    #[test]
    fn hides_pending_split_blocks_and_emits_block_critic_markup() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [{ "type": "text", "text": "First half " }]
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_split_1",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "split"
                        }
                    },
                    "content": [{ "type": "text", "text": "second half." }]
                },
                {
                    "type": "paragraph",
                    "content": [{
                        "type": "text",
                        "text": "Only suggested insert text",
                        "marks": [{
                            "type": "suggestionInsert",
                            "attrs": { "id": "sug_only_ins", "authorId": "u:bob", "authorName": "Bob" }
                        }]
                    }]
                },
                {
                    "type": "horizontalRule",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_hr_ins",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "insert"
                        }
                    }
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_plain_ins",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "insert"
                        }
                    },
                    "content": [{ "type": "text", "text": "Plain inserted block" }]
                },
                {
                    "type": "horizontalRule"
                },
                {
                    "type": "paragraph",
                    "attrs": {
                        "suggestionBlock": {
                            "id": "sug_split_standalone",
                            "authorId": "u:bob",
                            "authorName": "Bob",
                            "op": "split"
                        }
                    },
                    "content": [{ "type": "text", "text": "Standalone split after HR" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        {
                            "type": "text",
                            "text": "oldA",
                            "marks": [{
                                "type": "suggestionDelete",
                                "attrs": { "id": "sug_diff_a", "authorId": "u:bob", "authorName": "Bob" }
                            }]
                        },
                        {
                            "type": "text",
                            "text": "newB",
                            "marks": [{
                                "type": "suggestionInsert",
                                "attrs": { "id": "sug_diff_b", "authorId": "u:bob", "authorName": "Bob" }
                            }]
                        }
                    ]
                }
            ]
        }));

        let (baseline, summary) =
            project_markdown_and_summary(&doc, MarkdownExportMode::AcceptedBaseline).unwrap();
        assert_eq!(baseline.markdown, "First half \n\n---\n\noldA");
        assert_eq!(summary.open_suggestion_count, 7);

        let critic = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
            .unwrap()
            .markdown;
        assert_eq!(
            critic,
            concat!(
                "First half \n\n",
                "second half.\n\n",
                "{++Only suggested insert text++}\n\n",
                "{++---++}\n\n",
                "{++Plain inserted block++}\n\n",
                "---\n\n",
                "Standalone split after HR\n\n",
                "{--oldA--}{++newB++}"
            )
        );
    }

    #[test]
    fn hides_split_blocks_in_ordered_lists() {
        let doc = doc_from_pm(json!({
            "type": "doc",
            "content": [{
                "type": "orderedList",
                "attrs": { "start": 10 },
                "content": [
                    {
                        "type": "listItem",
                        "content": [{
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Lead " }]
                        }]
                    },
                    {
                        "type": "listItem",
                        "attrs": {
                            "suggestionBlock": {
                                "id": "sug_list_split",
                                "authorId": "u:bob",
                                "authorName": "Bob",
                                "op": "split"
                            }
                        },
                        "content": [
                            {
                                "type": "heading",
                                "attrs": { "level": 2 },
                                "content": [
                                    { "type": "text", "text": "# tail" },
                                    { "type": "hardBreak" },
                                    { "type": "text", "text": "- bullet after br" }
                                ]
                            },
                            {
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Followup body." }]
                            }
                        ]
                    }
                ]
            }]
        }));

        let md = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(md, "10. Lead ");

        // A split paragraph inside a list item is hidden as well.
        let doc_para = doc_from_pm(json!({
            "type": "doc",
            "content": [{
                "type": "orderedList",
                "attrs": { "start": 10 },
                "content": [
                    {
                        "type": "listItem",
                        "content": [{
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Lead " }]
                        }]
                    },
                    {
                        "type": "listItem",
                        "attrs": {
                            "suggestionBlock": {
                                "id": "sug_list_split_p",
                                "authorId": "u:bob",
                                "authorName": "Bob",
                                "op": "split"
                            }
                        },
                        "content": [
                            {
                                "type": "paragraph",
                                "content": [
                                    { "type": "text", "text": "- mid" },
                                    { "type": "hardBreak" },
                                    { "type": "text", "text": "- next line" }
                                ]
                            },
                            {
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Second block." }]
                            }
                        ]
                    }
                ]
            }]
        }));

        let md_para = project_markdown(&doc_para, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown;
        assert_eq!(md_para, "10. Lead ");
    }
}
