use loro::{Container, LoroDoc, LoroList, LoroMap, LoroText, LoroValue, ValueOrContainer};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::schema::{
    read_node_name, summarize_doc_validated, validate_doc_schema, DocSummary, ATTRIBUTES_KEY,
    CHILDREN_KEY, ROOT_DOC_KEY,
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
}

/// Projects the canonical `"doc"` container tree to lossless CommonMark + GFM Markdown.
pub fn project_markdown(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
) -> Result<ProjectedMarkdown, CoreError> {
    validate_doc_schema(doc)?;
    project_markdown_validated(doc, mode)
}

/// Validates schema once and projects both Markdown and structural `DocSummary`.
pub fn project_markdown_and_summary(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
) -> Result<(ProjectedMarkdown, DocSummary), CoreError> {
    validate_doc_schema(doc)?;
    let projected = project_markdown_validated(doc, mode)?;
    let summary = summarize_doc_validated(doc);
    Ok((projected, summary))
}

fn project_markdown_validated(
    doc: &LoroDoc,
    mode: MarkdownExportMode,
) -> Result<ProjectedMarkdown, CoreError> {
    let root = doc.get_map(ROOT_DOC_KEY);
    let blocks: Vec<String> = if let Some(ValueOrContainer::Container(Container::List(children))) =
        root.get(CHILDREN_KEY)
    {
        render_blocks_in_list(&children, mode, false)?
            .into_iter()
            .map(|(_, content)| content)
            .collect()
    } else {
        Vec::new()
    };

    // An initialized empty doc contains a single empty paragraph; project cleanly to "".
    let markdown = if blocks.len() == 1 && blocks[0].is_empty() {
        String::new()
    } else {
        blocks.join("\n\n")
    };

    Ok(ProjectedMarkdown { markdown })
}

fn suggestion_block_op(map: &LoroMap) -> Option<String> {
    let Some(ValueOrContainer::Container(Container::Map(attrs))) = map.get(ATTRIBUTES_KEY) else {
        return None;
    };
    let Some(ValueOrContainer::Value(LoroValue::Map(sb))) = attrs.get("suggestionBlock") else {
        return None;
    };
    match sb.get("op") {
        Some(LoroValue::String(op)) => Some(op.to_string()),
        _ => None,
    }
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
) -> Result<Option<String>, CoreError> {
    let block_op = suggestion_block_op(map);
    if mode == MarkdownExportMode::AcceptedBaseline && block_op.as_deref() == Some("insert") {
        return Ok(None);
    }

    let node_name = read_node_name(map)?;
    let rendered = match node_name.as_str() {
        "paragraph" => {
            let inline = render_inline_children(map, mode, in_table_cell)?;
            if mode == MarkdownExportMode::AcceptedBaseline
                && inline.had_source_content
                && inline.text.is_empty()
            {
                return Ok(None);
            }
            if in_table_cell {
                inline.text
            } else {
                escape_line_leading_syntax(&inline.text)
            }
        }
        "heading" => {
            let level = read_attr_i64(map, "level").unwrap_or(1).clamp(1, 6) as usize;
            let hashes = "#".repeat(level);
            let inline = render_inline_children(map, mode, in_table_cell)?;
            if mode == MarkdownExportMode::AcceptedBaseline
                && inline.had_source_content
                && inline.text.is_empty()
            {
                return Ok(None);
            }
            let text = inline.text.replace('\n', " ").trim_end().to_owned();
            if text.is_empty() {
                hashes
            } else {
                format!("{hashes} {text}")
            }
        }
        "blockquote" => {
            let inner = render_child_blocks(map, mode, in_table_cell)?.join("\n\n");
            if inner.is_empty() {
                ">".to_owned()
            } else {
                inner
                    .split('\n')
                    .map(|line| {
                        if line.is_empty() {
                            ">".to_owned()
                        } else {
                            format!("> {line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        "bulletList" => render_list(map, ListKind::Bullet, mode)?,
        "orderedList" => {
            let start = read_attr_i64(map, "start").unwrap_or(1).max(0) as usize;
            render_list(map, ListKind::Ordered(start), mode)?
        }
        "taskList" => render_list(map, ListKind::Task, mode)?,
        "codeBlock" => match render_code_block(map, mode) {
            Some(code) => code,
            None => return Ok(None),
        },
        "table" => render_table(map, mode)?,
        "horizontalRule" => "---".to_owned(),
        "listItem" => render_list_item(map, "- ", 2, mode)?,
        "taskItem" => {
            let checked = read_attr_bool(map, "checked").unwrap_or(false);
            let prefix = if checked { "- [x] " } else { "- [ ] " };
            render_list_item(map, prefix, 2, mode)?
        }
        _ => String::new(),
    };

    let rendered = if mode == MarkdownExportMode::CriticMarkup {
        match block_op.as_deref() {
            Some("delete")
                if !rendered.is_empty() && !is_fully_wrapped_by(&rendered, "{--", "--}") =>
            {
                format!("{{--{rendered}--}}")
            }
            Some("insert")
                if !rendered.is_empty() && !is_fully_wrapped_by(&rendered, "{++", "++}") =>
            {
                format!("{{++{rendered}++}}")
            }
            _ => rendered,
        }
    } else {
        rendered
    };

    Ok(Some(rendered))
}

fn render_blocks_in_list(
    children: &LoroList,
    mode: MarkdownExportMode,
    in_table_cell: bool,
) -> Result<Vec<(String, String)>, CoreError> {
    render_blocks_in_list_from(children, 0, mode, in_table_cell)
}

fn render_blocks_in_list_from(
    children: &LoroList,
    start_idx: usize,
    mode: MarkdownExportMode,
    in_table_cell: bool,
) -> Result<Vec<(String, String)>, CoreError> {
    let mut out: Vec<(String, String)> = Vec::new();
    for idx in start_idx..children.len() {
        let Some(ValueOrContainer::Container(Container::Map(child_map))) = children.get(idx) else {
            continue;
        };
        let node_name = read_node_name(&child_map)?;
        if mode == MarkdownExportMode::AcceptedBaseline
            && suggestion_block_op(&child_map).as_deref() == Some("split")
            && matches!(node_name.as_str(), "paragraph" | "heading")
        {
            if let Some((prev_name, prev_content)) = out.last_mut() {
                if matches!(prev_name.as_str(), "paragraph" | "heading") {
                    let inline = render_inline_children(&child_map, mode, in_table_cell)?;
                    if inline.had_source_content && inline.text.is_empty() {
                        continue;
                    }
                    if prev_name == "heading" {
                        let split_text = inline.text.replace('\n', " ");
                        let split_trimmed = split_text.trim_end();
                        if !split_trimmed.is_empty() {
                            if prev_content.chars().all(|c| c == '#') {
                                prev_content.push(' ');
                            }
                            prev_content.push_str(split_trimmed);
                        }
                    } else {
                        let appended = if in_table_cell {
                            inline.text
                        } else {
                            escape_subsequent_lines_leading_syntax(&inline.text)
                        };
                        prev_content.push_str(&appended);
                    }
                    continue;
                }
            }
        }
        if let Some(rendered) = render_block(&child_map, mode, in_table_cell)? {
            out.push((node_name, rendered));
        }
    }
    Ok(out)
}

fn render_child_blocks(
    map: &LoroMap,
    mode: MarkdownExportMode,
    in_table_cell: bool,
) -> Result<Vec<String>, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(Vec::new());
    };
    Ok(render_blocks_in_list(&children, mode, in_table_cell)?
        .into_iter()
        .map(|(_, content)| content)
        .collect())
}

#[derive(Clone, Copy)]
enum ListKind {
    Bullet,
    Ordered(usize),
    Task,
}

fn append_indented_list_block(out: &mut String, node_name: &str, content: &str, indent: &str) {
    let is_nested_list = matches!(node_name, "bulletList" | "orderedList" | "taskList");
    if is_nested_list {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
    for (line_idx, line) in content.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        if !line.is_empty() {
            out.push_str(indent);
            out.push_str(line);
        }
    }
}

fn try_merge_split_list_item(
    prev_item: &mut String,
    prev_indent_width: usize,
    item_children: &LoroList,
    mode: MarkdownExportMode,
) -> Result<bool, CoreError> {
    let indent = " ".repeat(prev_indent_width);
    for idx in 0..item_children.len() {
        let Some(ValueOrContainer::Container(Container::Map(child_map))) = item_children.get(idx)
        else {
            continue;
        };
        if suggestion_block_op(&child_map).as_deref() == Some("insert") {
            continue;
        }
        let node_name = read_node_name(&child_map)?;
        if !matches!(node_name.as_str(), "paragraph" | "heading") {
            if render_block(&child_map, mode, false)?.is_none() {
                continue;
            }
            return Ok(false);
        }

        let inline = render_inline_children(&child_map, mode, false)?;
        if inline.had_source_content && inline.text.is_empty() {
            continue;
        }

        let first_text = if node_name == "heading" {
            inline.text.replace('\n', " ").trim_end().to_owned()
        } else {
            escape_subsequent_lines_leading_syntax(&inline.text)
        };

        let mut lines = first_text.split('\n');
        if let Some(first_line) = lines.next() {
            prev_item.push_str(first_line);
        }
        for cont in lines {
            prev_item.push('\n');
            if !cont.is_empty() {
                prev_item.push_str(&indent);
                prev_item.push_str(cont);
            }
        }

        let remaining = render_blocks_in_list_from(item_children, idx + 1, mode, false)?;
        for (child_name, content) in remaining {
            append_indented_list_block(prev_item, &child_name, &content, &indent);
        }
        return Ok(true);
    }
    Ok(false)
}

fn render_list(
    map: &LoroMap,
    kind: ListKind,
    mode: MarkdownExportMode,
) -> Result<String, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(String::new());
    };

    let mut items: Vec<(String, usize)> = Vec::new();
    let mut ordinal = match kind {
        ListKind::Ordered(start) => start,
        _ => 1,
    };

    for idx in 0..children.len() {
        let Some(ValueOrContainer::Container(Container::Map(item_map))) = children.get(idx) else {
            continue;
        };
        let item_op = suggestion_block_op(&item_map);
        if mode == MarkdownExportMode::AcceptedBaseline {
            if item_op.as_deref() == Some("insert") {
                continue;
            }
            if item_op.as_deref() == Some("split") {
                if let Some((prev_item, prev_indent_width)) = items.last_mut() {
                    if let Some(ValueOrContainer::Container(Container::List(item_children))) =
                        item_map.get(CHILDREN_KEY)
                    {
                        if try_merge_split_list_item(
                            prev_item,
                            *prev_indent_width,
                            &item_children,
                            mode,
                        )? {
                            continue;
                        }
                    }
                }
            }
        }

        let (marker, indent_width) = match kind {
            ListKind::Bullet => ("- ".to_owned(), 2usize),
            ListKind::Ordered(_) => {
                let m = format!("{ordinal}. ");
                ordinal += 1;
                let w = m.len();
                (m, w)
            }
            ListKind::Task => {
                let checked = read_attr_bool(&item_map, "checked").unwrap_or(false);
                let m = if checked { "- [x] " } else { "- [ ] " };
                (m.to_owned(), 2usize)
            }
        };

        let mut rendered_item = render_list_item(&item_map, &marker, indent_width, mode)?;
        if mode == MarkdownExportMode::CriticMarkup {
            match item_op.as_deref() {
                Some("delete")
                    if !rendered_item.is_empty()
                        && !is_fully_wrapped_by(&rendered_item, "{--", "--}") =>
                {
                    rendered_item = format!("{{--{rendered_item}--}}");
                }
                Some("insert")
                    if !rendered_item.is_empty()
                        && !is_fully_wrapped_by(&rendered_item, "{++", "++}") =>
                {
                    rendered_item = format!("{{++{rendered_item}++}}");
                }
                _ => {}
            }
        }
        items.push((rendered_item, indent_width));
    }

    Ok(items
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("\n"))
}

fn render_list_item(
    map: &LoroMap,
    marker: &str,
    indent_width: usize,
    mode: MarkdownExportMode,
) -> Result<String, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(marker.trim_end().to_owned());
    };

    let indent = " ".repeat(indent_width);
    let rendered_children = render_blocks_in_list(&children, mode, false)?;

    if rendered_children.is_empty() {
        return Ok(marker.trim_end().to_owned());
    }

    let mut out = String::new();
    for (idx, (child_name, content)) in rendered_children.iter().enumerate() {
        if idx == 0 {
            let mut lines = content.split('\n');
            if let Some(first) = lines.next() {
                if first.is_empty() {
                    out.push_str(marker.trim_end());
                } else {
                    out.push_str(marker);
                    out.push_str(first);
                }
            }
            for cont in lines {
                out.push('\n');
                if !cont.is_empty() {
                    out.push_str(&indent);
                    out.push_str(cont);
                }
            }
        } else {
            append_indented_list_block(&mut out, child_name, content, &indent);
        }
    }

    Ok(out)
}

fn render_code_block(map: &LoroMap, mode: MarkdownExportMode) -> Option<String> {
    let raw_lang = read_attr_string(map, "language")
        .or_else(|| read_attr_string(map, "lang"))
        .unwrap_or_default();
    let lang: String = raw_lang
        .chars()
        .filter(|&c| c != '\n' && c != '\r' && c != '`')
        .collect();

    let mut code = String::new();
    let mut had_source_content = false;
    if let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) {
        for idx in 0..children.len() {
            if let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(idx) {
                let (chunk, chunk_had_source) = extract_code_block_text(&text, mode);
                had_source_content |= chunk_had_source;
                code.push_str(&chunk);
            }
        }
    }

    if mode == MarkdownExportMode::AcceptedBaseline && had_source_content && code.is_empty() {
        return None;
    }

    let max_ticks = max_contiguous_char(&code, '`');
    let fence = "`".repeat(max_ticks.max(2) + 1);

    let mut out = String::new();
    out.push_str(&fence);
    out.push_str(lang.trim());
    out.push('\n');
    if !code.is_empty() {
        out.push_str(&code);
        if !code.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&fence);
    Some(out)
}

fn extract_code_block_text(text: &LoroText, mode: MarkdownExportMode) -> (String, bool) {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        let plain = text.to_string();
        let had = !plain.is_empty();
        return (plain, had);
    };
    let mut segments: Vec<(CriticState, String)> = Vec::new();
    let mut had_source_content = false;
    for run in runs.iter() {
        let LoroValue::Map(run_map) = run else {
            continue;
        };
        let Some(LoroValue::String(s)) = run_map.get("insert") else {
            continue;
        };
        if s.is_empty() {
            continue;
        }
        had_source_content = true;
        let mut ins_ids: Vec<&str> = Vec::new();
        let mut del_ids: Vec<&str> = Vec::new();
        if let Some(LoroValue::Map(attrs)) = run_map.get("attributes") {
            for (k, v) in attrs.iter() {
                if matches!(v, LoroValue::Null | LoroValue::Bool(false)) {
                    continue;
                }
                if let Some(id) = k.strip_prefix("suggestionInsert:") {
                    ins_ids.push(id);
                } else if let Some(id) = k.strip_prefix("suggestionDelete:") {
                    del_ids.push(id);
                }
            }
        }
        if mode == MarkdownExportMode::AcceptedBaseline {
            if ins_ids.is_empty() {
                if let Some(last) = segments.last_mut() {
                    if last.0 == CriticState::None {
                        last.1.push_str(s.as_str());
                        continue;
                    }
                }
                segments.push((CriticState::None, s.to_string()));
            }
            continue;
        }

        let critic = critic_state_from_ids(&ins_ids, &del_ids);
        if let Some(last) = segments.last_mut() {
            if last.0 == critic {
                last.1.push_str(s.as_str());
                continue;
            }
        }
        segments.push((critic, s.to_string()));
    }

    let mut out = String::new();
    let mut idx = 0;
    while idx < segments.len() {
        if idx + 1 < segments.len() {
            if let (CriticState::Delete(Some(del_id)), CriticState::Insert(Some(ins_id))) =
                (&segments[idx].0, &segments[idx + 1].0)
            {
                if del_id == ins_id {
                    out.push_str("{~~");
                    out.push_str(&segments[idx].1);
                    out.push_str("~>");
                    out.push_str(&segments[idx + 1].1);
                    out.push_str("~~}");
                    idx += 2;
                    continue;
                }
            }
        }
        match &segments[idx].0 {
            CriticState::None => out.push_str(&segments[idx].1),
            CriticState::Insert(_) => {
                out.push_str("{++");
                out.push_str(&segments[idx].1);
                out.push_str("++}");
            }
            CriticState::Delete(_) => {
                out.push_str("{--");
                out.push_str(&segments[idx].1);
                out.push_str("--}");
            }
            CriticState::InsertAndDelete => {
                out.push_str("{++{--");
                out.push_str(&segments[idx].1);
                out.push_str("--}++}");
            }
        }
        idx += 1;
    }
    (out, had_source_content)
}

fn render_table(map: &LoroMap, mode: MarkdownExportMode) -> Result<String, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(row_list))) = map.get(CHILDREN_KEY) else {
        return Ok(String::new());
    };

    let mut rows: Vec<Vec<(String, Option<String>)>> = Vec::new();
    for r_idx in 0..row_list.len() {
        let Some(ValueOrContainer::Container(Container::Map(row_map))) = row_list.get(r_idx) else {
            continue;
        };
        if mode == MarkdownExportMode::AcceptedBaseline
            && suggestion_block_op(&row_map).as_deref() == Some("insert")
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
                    && suggestion_block_op(&cell_map).as_deref() == Some("insert")
                {
                    continue;
                }
                let align = read_attr_string(&cell_map, "align");
                let cell_blocks = render_child_blocks(&cell_map, mode, true)?;
                let cell_text = cell_blocks.join("<br>").replace('\n', "<br>");
                cells.push((cell_text, align));
            }
        }
        rows.push(cells);
    }

    if rows.is_empty() {
        return Ok(String::new());
    }

    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
    if col_count == 0 {
        return Ok(String::new());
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

    let format_row = |cells: &[(String, Option<String>)]| -> String {
        let mut line = String::from("|");
        for col_idx in 0..col_count {
            let content = cells
                .get(col_idx)
                .map(|(text, _)| text.as_str())
                .unwrap_or("");
            line.push(' ');
            line.push_str(content);
            line.push_str(" |");
        }
        line
    };

    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(format_row(&rows[0]));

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
    lines.push(sep);

    for row in rows.iter().skip(1) {
        lines.push(format_row(row));
    }

    Ok(lines.join("\n"))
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

struct RenderedInline {
    text: String,
    had_source_content: bool,
}

fn render_inline_children(
    map: &LoroMap,
    mode: MarkdownExportMode,
    in_table_cell: bool,
) -> Result<RenderedInline, CoreError> {
    let Some(ValueOrContainer::Container(Container::List(children))) = map.get(CHILDREN_KEY) else {
        return Ok(RenderedInline {
            text: String::new(),
            had_source_content: false,
        });
    };

    let mut pieces = Vec::new();
    let had_source_content = collect_inline_pieces(&children, mode, in_table_cell, &mut pieces)?;

    let mut out = String::new();
    let mut idx = 0;
    while idx < pieces.len() {
        match &pieces[idx] {
            InlinePiece::Raw(raw) => {
                out.push_str(raw);
                idx += 1;
            }
            InlinePiece::Text { .. } => {
                let start = idx;
                while idx < pieces.len() && matches!(pieces[idx], InlinePiece::Text { .. }) {
                    idx += 1;
                }
                let mut runs: Vec<(String, EffectiveMarks)> = Vec::new();
                for piece in &pieces[start..idx] {
                    if let InlinePiece::Text { text, marks } = piece {
                        if let Some(last) = runs.last_mut() {
                            if last.1 == *marks {
                                last.0.push_str(text);
                                continue;
                            }
                        }
                        runs.push((text.clone(), marks.clone()));
                    }
                }
                out.push_str(&render_text_runs_at_level(&runs, 0, in_table_cell));
            }
        }
    }

    Ok(RenderedInline {
        text: out,
        had_source_content,
    })
}

fn collect_inline_pieces(
    children: &LoroList,
    mode: MarkdownExportMode,
    in_table_cell: bool,
    out: &mut Vec<InlinePiece>,
) -> Result<bool, CoreError> {
    let mut had_source_content = false;
    for idx in 0..children.len() {
        let Some(child) = children.get(idx) else {
            continue;
        };
        match child {
            ValueOrContainer::Container(Container::Text(text)) => {
                had_source_content |= collect_loro_text_runs(&text, mode, out);
            }
            ValueOrContainer::Container(Container::Map(child_map)) => {
                let name = read_node_name(&child_map)?;
                let op = suggestion_block_op(&child_map);
                if matches!(name.as_str(), "hardBreak" | "image") {
                    had_source_content = true;
                }
                if mode == MarkdownExportMode::AcceptedBaseline && op.as_deref() == Some("insert") {
                    continue;
                }
                match name.as_str() {
                    "hardBreak" => {
                        if in_table_cell {
                            out.push(InlinePiece::Raw("<br>".to_owned()));
                        } else {
                            out.push(InlinePiece::Raw("  \n".to_owned()));
                        }
                    }
                    "image" => {
                        let src = read_attr_string(&child_map, "src").unwrap_or_default();
                        let alt = read_attr_string(&child_map, "alt").unwrap_or_default();
                        let title = read_attr_string(&child_map, "title");
                        let mut rendered =
                            render_image(&src, &alt, title.as_deref(), in_table_cell);
                        if mode == MarkdownExportMode::CriticMarkup {
                            match op.as_deref() {
                                Some("insert") => {
                                    rendered = format!("{{++{rendered}++}}");
                                }
                                Some("delete") => {
                                    rendered = format!("{{--{rendered}--}}");
                                }
                                _ => {}
                            }
                        }
                        out.push(InlinePiece::Raw(rendered));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(had_source_content)
}

fn collect_loro_text_runs(
    text: &LoroText,
    mode: MarkdownExportMode,
    out: &mut Vec<InlinePiece>,
) -> bool {
    let LoroValue::List(runs) = text.get_richtext_value() else {
        let plain = text.to_string();
        if !plain.is_empty() {
            out.push(InlinePiece::Text {
                text: plain,
                marks: EffectiveMarks::default(),
            });
            return true;
        }
        return false;
    };

    let mut had_source_content = false;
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
        had_source_content = true;

        let mut marks = EffectiveMarks::default();
        let mut ins_ids: Vec<&str> = Vec::new();
        let mut del_ids: Vec<&str> = Vec::new();

        if let Some(LoroValue::Map(attrs_map)) = run_map.get("attributes") {
            for (key, val) in attrs_map.iter() {
                if matches!(val, LoroValue::Null | LoroValue::Bool(false)) {
                    continue;
                }
                if let Some(id) = key.strip_prefix("suggestionInsert:") {
                    ins_ids.push(id);
                } else if let Some(id) = key.strip_prefix("suggestionDelete:") {
                    del_ids.push(id);
                } else if key.starts_with("suggestionFormat:") {
                    // Format suggestions are non-baseline metadata.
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

        if mode == MarkdownExportMode::AcceptedBaseline && !ins_ids.is_empty() {
            continue;
        }

        if mode == MarkdownExportMode::CriticMarkup {
            marks.critic = critic_state_from_ids(&ins_ids, &del_ids);
        }

        out.push(InlinePiece::Text {
            text: text_str.to_string(),
            marks,
        });
    }
    had_source_content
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
) -> String {
    if runs.is_empty() {
        return String::new();
    }

    match level {
        0 => {
            let mut segments: Vec<(&CriticState, &[(String, EffectiveMarks)])> = Vec::new();
            let mut i = 0;
            while i < runs.len() {
                let critic = &runs[i].1.critic;
                let start = i;
                while i < runs.len() && &runs[i].1.critic == critic {
                    i += 1;
                }
                segments.push((critic, &runs[start..i]));
            }

            let mut out = String::new();
            let mut s_idx = 0;
            while s_idx < segments.len() {
                if s_idx + 1 < segments.len() {
                    if let (CriticState::Delete(Some(del_id)), CriticState::Insert(Some(ins_id))) =
                        (segments[s_idx].0, segments[s_idx + 1].0)
                    {
                        if del_id == ins_id {
                            let del_inner =
                                render_text_runs_at_level(segments[s_idx].1, 1, in_table_cell);
                            let ins_inner =
                                render_text_runs_at_level(segments[s_idx + 1].1, 1, in_table_cell);
                            out.push_str("{~~");
                            out.push_str(&del_inner);
                            out.push_str("~>");
                            out.push_str(&ins_inner);
                            out.push_str("~~}");
                            s_idx += 2;
                            continue;
                        }
                    }
                }
                let inner = render_text_runs_at_level(segments[s_idx].1, 1, in_table_cell);
                match segments[s_idx].0 {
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
                s_idx += 1;
            }
            out
        }
        1 => {
            let mut out = String::new();
            let mut i = 0;
            while i < runs.len() {
                let link = runs[i].1.link.clone();
                let start = i;
                while i < runs.len() && runs[i].1.link == link {
                    i += 1;
                }
                let inner = render_text_runs_at_level(&runs[start..i], 2, in_table_cell);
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
                    out.push_str(&escape_plain_text(&combined, in_table_cell));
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
        let inner = render_text_runs_at_level(&runs[start..i], level + 1, in_table_cell);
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

fn escape_plain_text(input: &str, in_table_cell: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '<' | '>')
            || (in_table_cell && c == '|')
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

    if matches!(bytes[idx], b'#' | b'-' | b'+') {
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

fn escape_subsequent_lines_leading_syntax(text: &str) -> String {
    let Some((first, rest)) = text.split_once('\n') else {
        return text.to_owned();
    };
    let escaped_rest = escape_line_leading_syntax(rest);
    format!("{first}\n{escaped_rest}")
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

fn render_image(src: &str, alt: &str, title: Option<&str>, in_table_cell: bool) -> String {
    let escaped_alt = escape_image_alt(alt, in_table_cell);
    let dest = format_destination(src, in_table_cell);
    match title {
        Some(t) if !t.is_empty() => {
            let escaped_title = escape_title(t, in_table_cell);
            format!("![{escaped_alt}]({dest} \"{escaped_title}\")")
        }
        _ => format!("![{escaped_alt}]({dest})"),
    }
}

fn escape_image_alt(alt: &str, in_table_cell: bool) -> String {
    let mut out = String::with_capacity(alt.len());
    for c in alt.chars() {
        if matches!(c, '\\' | '[' | ']') || (in_table_cell && c == '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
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
    let needs_angle = cleaned
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>'));
    if needs_angle {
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
    } else if in_table_cell {
        escape_table_pipes(&cleaned)
    } else {
        cleaned
    }
}

fn escape_title(title: &str, in_table_cell: bool) -> String {
    let mut out = String::with_capacity(title.len());
    for c in title.chars() {
        if c == '\r' || c == '\n' {
            continue;
        }
        if matches!(c, '\\' | '"') || (in_table_cell && c == '|') {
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
            "Standardize on Postgres 14 today.Unaccepted split block\n\nProposed deleted baseline block"
        );

        let critic = project_markdown(&doc, MarkdownExportMode::CriticMarkup)
            .unwrap()
            .markdown;
        assert!(critic.contains("Standardize on Postgres {~~14~>16~~} today."));
        assert!(critic.contains("{++Unaccepted inserted paragraph++}"));
        assert!(critic.contains("{--Proposed deleted baseline block--}"));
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
    fn preserves_split_baseline_omits_insert_only_paragraphs_and_emits_block_critic_markup() {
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
        assert_eq!(
            baseline.markdown,
            "First half second half.\n\n---\n\nStandalone split after HR\n\noldA"
        );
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
    fn merges_split_ordered_list_item_without_midline_escaping_or_misindentation() {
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
        assert_eq!(
            md,
            "10. Lead # tail   - bullet after br\n\n    Followup body."
        );

        // Also verify paragraph split inside wide ordered list preserves 4-space continuation indent.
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
        assert_eq!(
            md_para,
            "10. Lead - mid  \n    \\- next line\n\n    Second block."
        );
    }
}
