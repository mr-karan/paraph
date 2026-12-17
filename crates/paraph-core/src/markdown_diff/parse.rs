use std::ops::Range;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};

use crate::markdown::{is_slug_byte, wiki_link_prefix, MAX_WIKI_SLUG_LEN};
use crate::{is_safe_image_src, is_safe_link_href, CoreError, MAX_SCHEMA_DEPTH};

use super::{node, normalize_node};

struct Frame {
    kind: &'static str,
    attrs: Value,
    content: Vec<Value>,
}

impl Frame {
    fn new(kind: &'static str, attrs: Value) -> Self {
        Self {
            kind,
            attrs,
            content: Vec::new(),
        }
    }

    fn push(&mut self, child: Value) {
        let inline = matches!(
            child["type"].as_str(),
            Some("text" | "image" | "hardBreak" | "footnoteReference")
        );
        if inline && matches!(self.kind, "listItem" | "taskItem") {
            if let Some(last) = self
                .content
                .last_mut()
                .filter(|last| last["type"] == "paragraph")
            {
                last["content"].as_array_mut().unwrap().push(child);
            } else {
                self.content
                    .push(node("paragraph", Value::Null, vec![child]));
            }
        } else {
            self.content.push(child);
        }
    }

    fn finish(mut self) -> Vec<Value> {
        match self.kind {
            "tableHeader" | "tableCell" => {
                self.content = vec![node("paragraph", Value::Null, self.content)];
            }
            "codeBlock" | "htmlBlock" => {
                if let Some(last) = self.content.last_mut() {
                    let text = last["text"].as_str().unwrap_or_default();
                    last["text"] = json!(text.strip_suffix('\n').unwrap_or(text));
                }
                if self.kind == "htmlBlock" {
                    self.kind = "paragraph";
                }
            }
            "bulletList" | "orderedList" => return finish_list(self),
            _ => {}
        }
        vec![node(self.kind, self.attrs, self.content)]
    }
}

fn finish_list(frame: Frame) -> Vec<Value> {
    let mut lists = Vec::new();
    let mut items = frame.content.into_iter().enumerate().peekable();
    while let Some((index, item)) = items.next() {
        let task = item["type"] == "taskItem";
        let mut group = vec![item];
        while items
            .peek()
            .is_some_and(|(_, item)| (item["type"] == "taskItem") == task)
        {
            group.push(items.next().unwrap().1);
        }
        let kind = if task { "taskList" } else { frame.kind };
        let attrs = frame.attrs["start"]
            .as_u64()
            .map_or(Value::Null, |start| json!({"start": start + index as u64}));
        lists.push(node(kind, attrs, group));
    }
    lists
}

fn url_attrs(key: &str, url: &str, title: &str) -> Value {
    let mut attrs = json!({ key: url });
    if !title.is_empty() {
        attrs["title"] = json!(title);
    }
    attrs
}

// GFM can pair underscores as emphasis even across a wiki-link boundary.
fn wiki_link_underscore(markdown: &str, pos: usize) -> bool {
    if markdown.as_bytes()[pos] != b'_' {
        return false;
    }
    let preceding = markdown[..pos]
        .bytes()
        .rev()
        .take(MAX_WIKI_SLUG_LEN)
        .take_while(|&b| is_slug_byte(b))
        .count();
    (pos - preceding)
        .checked_sub(2)
        .is_some_and(|start| markdown.get(start..).and_then(wiki_link_prefix).is_some())
}

/// Parses CommonMark with GFM extensions into canonical ProseMirror block objects.
pub fn parse_markdown_to_blocks(markdown: &str) -> Result<Vec<Value>, CoreError> {
    Ok(parse_markdown_with_sources(markdown, &mut Vec::new())?
        .into_iter()
        .map(|(block, _)| block)
        .collect())
}

pub(super) fn parse_markdown_with_sources<'a>(
    markdown: &'a str,
    warnings: &mut Vec<String>,
) -> Result<Vec<(Value, Option<&'a str>)>, CoreError> {
    let mut warn = |message: &str| {
        if !warnings.iter().any(|s| s == message) {
            warnings.push(message.to_owned());
        }
    };
    let mut lines = markdown.trim_start_matches('\u{feff}').lines();
    if let Some(delimiter @ ("---" | "+++")) = lines.next().map(str::trim_end) {
        if lines.any(|line| {
            line.trim_end() == delimiter || (delimiter == "---" && line.trim_end() == "...")
        }) {
            warn(
                "Front matter is interpreted as Markdown body content. Metadata is not preserved.",
            );
        }
    }
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES;
    // Inspect math with a separate parser so dollar signs do not change ordinary GFM parsing.
    if markdown.contains('$')
        && Parser::new_ext(markdown, options | Options::ENABLE_MATH)
            .any(|event| matches!(event, Event::InlineMath(_) | Event::DisplayMath(_)))
    {
        warn("Dollar-delimited math is treated as Markdown. Use a fenced math block to keep TeX source.");
    }
    let mut frames = vec![Frame::new("doc", Value::Null)];
    let mut marks: Vec<Option<Value>> = Vec::new();
    let mut alignments = Vec::new();
    let mut ranges = Vec::new();
    let mut block_start = 0;
    let parser = Parser::new_ext(markdown, options);
    let mut definitions: std::collections::HashSet<_> = parser
        .reference_definitions()
        .iter()
        .map(|(id, _)| id.to_lowercase())
        .collect();
    for (event, range) in parser.into_offset_iter() {
        match &event {
            Event::Start(Tag::Link { .. }) if markdown[range.clone()].starts_with("[]") => {
                warn("Links without a label are omitted.");
            }
            Event::Start(Tag::Image { id, .. } | Tag::Link { id, .. }) if !id.is_empty() => {
                definitions.remove(&id.to_lowercase());
            }
            _ => {}
        }
        if frames.len() == 1 {
            block_start = range.start;
        }
        let frame = frames.last_mut().unwrap();
        match event {
            Event::Start(Tag::Emphasis | Tag::Strong)
            | Event::End(TagEnd::Emphasis | TagEnd::Strong)
                if wiki_link_underscore(markdown, range.start)
                    || wiki_link_underscore(markdown, range.end - 1) =>
            {
                let delimiter = match event {
                    Event::Start(Tag::Strong) | Event::End(TagEnd::Strong) => "__",
                    _ => "_",
                };
                push_text(frame, delimiter, &marks, false);
            }
            Event::Start(tag) => {
                if frame.kind == "image" {
                    warn("Image alt text is kept as plain text without nested markup.");
                }
                let (kind, attrs) = match tag {
                    Tag::FootnoteDefinition(label) => {
                        ("footnoteDefinition", json!({"label": &*label}))
                    }
                    Tag::Paragraph => ("paragraph", Value::Null),
                    Tag::Heading { level, .. } => ("heading", json!({"level": level as u8})),
                    Tag::BlockQuote(_) => ("blockquote", Value::Null),
                    Tag::CodeBlock(CodeBlockKind::Fenced(info)) if !info.is_empty() => {
                        ("codeBlock", json!({"language": &*info}))
                    }
                    Tag::CodeBlock(_) => ("codeBlock", Value::Null),
                    Tag::HtmlBlock => ("htmlBlock", Value::Null),
                    Tag::List(Some(start)) => ("orderedList", json!({"start": start})),
                    Tag::List(None) => ("bulletList", Value::Null),
                    Tag::Item => ("listItem", Value::Null),
                    Tag::Table(aligns) => {
                        alignments = aligns;
                        ("table", Value::Null)
                    }
                    Tag::TableHead => ("tableHead", Value::Null),
                    Tag::TableRow => ("tableRow", Value::Null),
                    Tag::TableCell => {
                        let align = match alignments.get(frame.content.len()) {
                            Some(Alignment::Left) => json!("left"),
                            Some(Alignment::Center) => json!("center"),
                            Some(Alignment::Right) => json!("right"),
                            _ => Value::Null,
                        };
                        let kind = if frame.kind == "tableHead" {
                            "tableHeader"
                        } else {
                            "tableCell"
                        };
                        (kind, json!({"align": align}))
                    }
                    Tag::Image {
                        dest_url, title, ..
                    } => ("image", url_attrs("src", &dest_url, &title)),
                    Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } => {
                        let mark = match tag {
                            Tag::Strong => Some(json!({"type": "bold"})),
                            Tag::Emphasis => Some(json!({"type": "italic"})),
                            Tag::Strikethrough => Some(json!({"type": "strike"})),
                            Tag::Link {
                                dest_url, title, ..
                            } if is_safe_link_href(&dest_url) => Some(
                                json!({"type": "link", "attrs": url_attrs("href", &dest_url, &title)}),
                            ),
                            _ => {
                                warn("Blocked link destinations are removed. Only the label is kept.");
                                None
                            }
                        };
                        marks.push(mark);
                        continue;
                    }
                    _ => unreachable!("tag requires a disabled Markdown extension"),
                };
                if frames.len() > MAX_SCHEMA_DEPTH {
                    return Err(crate::SchemaError::ExceedsMaxDepth {
                        max_depth: MAX_SCHEMA_DEPTH,
                    }
                    .into());
                }
                frames.push(Frame::new(kind, attrs));
            }
            Event::End(
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link,
            ) => {
                marks.pop();
            }
            Event::End(tag) => {
                let mut completed = frames.pop().unwrap();
                let parent = frames.last_mut().unwrap();
                if tag == TagEnd::Image {
                    let alt: String = completed
                        .content
                        .iter()
                        .filter_map(|part| {
                            part["text"]
                                .as_str()
                                .or_else(|| part["attrs"]["alt"].as_str())
                        })
                        .collect();
                    if is_safe_image_src(completed.attrs["src"].as_str().unwrap()) {
                        for mark in marks.iter().flatten() {
                            if mark["type"] == "link" {
                                completed.attrs["href"] = mark["attrs"]["href"].clone();
                                completed.attrs["linkTitle"] = mark["attrs"]["title"].clone();
                            } else {
                                warn("Formatting around images is removed.");
                            }
                        }
                        completed.attrs["alt"] = json!(alt);
                        parent.push(node("image", completed.attrs, vec![]));
                    } else {
                        warn("Blocked image sources are removed. Only the alt text is kept.");
                        push_text(parent, &alt, &marks, false);
                    }
                } else {
                    if tag == TagEnd::TableHead {
                        completed.kind = "tableRow";
                    }
                    let blocks = completed.finish();
                    if parent.kind == "doc" {
                        let source = (blocks.len() == 1).then_some(block_start..range.end);
                        ranges.extend(std::iter::repeat_n(source, blocks.len()));
                    }
                    for child in blocks {
                        parent.push(child);
                    }
                }
            }
            Event::FootnoteReference(label) => {
                if !marks.is_empty() {
                    warn("Formatting around footnote references is removed.");
                }
                frame.push(node("footnoteReference", json!({"label": &*label}), vec![]));
            }
            Event::Rule => {
                if frame.kind == "doc" {
                    ranges.push(Some(range));
                }
                frame.push(node("horizontalRule", Value::Null, vec![]));
            }
            Event::TaskListMarker(checked) => {
                let item = frames
                    .iter_mut()
                    .rev()
                    .find(|frame| frame.kind == "listItem")
                    .expect("task marker belongs to a list item");
                item.kind = "taskItem";
                item.attrs = json!({"checked": checked});
            }
            Event::InlineHtml(text)
                if matches!(frame.kind, "tableCell" | "tableHeader")
                    && matches!(&*text, "<br>" | "<br/>" | "<br />") =>
            {
                frame.push(node("hardBreak", Value::Null, vec![]));
            }
            Event::Html(text) | Event::InlineHtml(text) => {
                warn("Raw HTML is saved as escaped text.");
                push_text(frame, &text, &marks, false);
            }
            Event::Text(text) => {
                push_text(frame, &text, &marks, false);
            }
            Event::Code(text) => {
                if frame.kind == "image" {
                    warn("Image alt text is kept as plain text without nested markup.");
                }
                push_text(frame, &text, &marks, true);
            }
            Event::SoftBreak => push_text(frame, "\n", &marks, false),
            Event::HardBreak if frame.kind == "image" => push_text(frame, "\n", &marks, false),
            Event::HardBreak => frame.push(node("hardBreak", Value::Null, vec![])),
            _ => unreachable!("event requires a disabled Markdown extension"),
        }
    }

    if !definitions.is_empty() {
        warn("Unused link definitions are omitted.");
    }
    let blocks = frames.pop().unwrap().content;
    if blocks.is_empty() {
        return Ok(vec![(json!({"type": "paragraph"}), None)]);
    }
    blocks
        .iter()
        .zip(ranges)
        .map(|(block, range)| {
            Ok((
                normalize_node(block, 1)?,
                range.map(|range| source_slice(markdown, range)),
            ))
        })
        .collect()
}

fn source_slice(markdown: &str, range: Range<usize>) -> &str {
    // The parser can exclude leading indentation and include a terminating newline.
    let start = markdown[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let start = if markdown[start..range.start].trim().is_empty() {
        start
    } else {
        range.start
    };
    if markdown[..range.end].ends_with('\n') {
        markdown[start..range.end].trim_end_matches(['\r', '\n'])
    } else {
        let end = markdown[range.end..]
            .find('\n')
            .map_or(markdown.len(), |i| range.end + i);
        &markdown[start..end]
    }
}

fn push_text(frame: &mut Frame, text: &str, marks: &[Option<Value>], code: bool) {
    if text.is_empty() {
        return;
    }
    let mut marks: Vec<&Value> = marks.iter().flatten().collect();
    let code_mark = json!({"type": "code"});
    if code {
        marks.push(&code_mark);
    }
    let mut value = json!({"type": "text", "text": text});
    if !marks.is_empty() {
        value["marks"] = json!(marks);
    }
    frame.push(value);
}
