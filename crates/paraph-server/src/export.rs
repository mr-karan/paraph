pub(crate) mod zip;

use argon2::password_hash::Encoding;
use loro::cursor::{Cursor, Side};
use loro::{Container, ContainerTrait, ExportMode, LoroDoc, LoroMap, LoroText, ValueOrContainer};
use paraph_core::{
    configure_loro_styles, init_empty_doc, project_markdown, project_markdown_with_comments,
    CoreError, MarkdownExportMode, ResolvedCommentSpan, CHILDREN_KEY, ROOT_DOC_KEY,
};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::{
    comments::{comment_mention_labels, CommentStatus, CommentThread},
    DbStore,
};

pub(crate) fn from_snapshot(snapshot: &[u8]) -> Result<LoroDoc, ServerError> {
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    if snapshot.is_empty() {
        init_empty_doc(&doc)?;
    } else {
        doc.import(snapshot).map_err(CoreError::Loro)?;
    }
    Ok(doc)
}

pub(crate) async fn persisted_doc(store: &DbStore, id: Uuid) -> Result<LoroDoc, ServerError> {
    let state = store.load_room_state(id).await?;
    let doc = from_snapshot(&state.snapshot_blob)?;
    for update in state.tail_updates {
        doc.import(&update.update_blob).map_err(CoreError::Loro)?;
    }
    Ok(doc)
}

pub(crate) fn bundle_documents(
    doc: &LoroDoc,
    threads: &[CommentThread],
) -> Result<[(&'static str, Vec<u8>); 3], ServerError> {
    let baseline = project_markdown(doc, MarkdownExportMode::AcceptedBaseline)?.markdown;
    let critic = critic_markdown(doc, threads)?;
    let snapshot = doc
        .export(ExportMode::Snapshot)
        .map_err(CoreError::Encode)?;
    Ok([
        ("document.md", baseline.into_bytes()),
        ("document.critic.md", critic.into_bytes()),
        ("document.loro", snapshot),
    ])
}

pub(crate) fn critic_markdown(
    doc: &LoroDoc,
    threads: &[CommentThread],
) -> Result<String, ServerError> {
    if threads
        .iter()
        .all(|thread| thread.status != CommentStatus::Open || thread.anchor_orphaned)
    {
        return Ok(project_markdown(doc, MarkdownExportMode::CriticMarkup)?.markdown);
    }
    let mut texts = Vec::new();
    collect_text(&doc.get_map(ROOT_DOC_KEY), &mut texts);
    let positions: std::collections::HashMap<_, _> = texts
        .iter()
        .enumerate()
        .map(|(index, text)| (text.id(), index))
        .collect();
    let mut spans = Vec::new();
    for thread in threads {
        if thread.status != CommentStatus::Open || thread.anchor_orphaned {
            continue;
        }
        let Some(root) = thread.messages.first() else {
            continue;
        };
        let Some((start, start_pos)) = resolve_boundary(doc, thread.start_cursor.as_deref()) else {
            continue;
        };
        let Some((end, end_pos)) = resolve_boundary(doc, thread.end_cursor.as_deref()) else {
            continue;
        };
        let (Some(&first), Some(&last)) = (positions.get(&start), positions.get(&end)) else {
            continue;
        };
        let Some(range) = texts.get(first..=last) else {
            continue;
        };
        let body_preview = comment_mention_labels(&root.body_md);
        for (offset, text) in range.iter().enumerate() {
            let start = if offset == 0 { start_pos } else { 0 };
            let end = if offset + 1 == range.len() {
                end_pos
            } else {
                text.len_unicode()
            };
            if start >= end {
                continue;
            }
            let start_utf16 = text
                .slice(0, start)
                .map_err(CoreError::Loro)?
                .encode_utf16()
                .count();
            let end_utf16 = start_utf16
                + text
                    .slice(start, end)
                    .map_err(CoreError::Loro)?
                    .encode_utf16()
                    .count();
            spans.push(ResolvedCommentSpan {
                comment_id: thread.id.to_string(),
                container_id: text.id().to_string(),
                start_utf16,
                end_utf16,
                author_name: root.author_name.clone(),
                body_preview: body_preview.clone(),
            });
        }
    }
    Ok(project_markdown_with_comments(doc, MarkdownExportMode::CriticMarkup, &spans)?.markdown)
}

fn collect_text(node: &LoroMap, texts: &mut Vec<LoroText>) {
    let Some(ValueOrContainer::Container(Container::List(children))) = node.get(CHILDREN_KEY)
    else {
        return;
    };
    children.for_each(|child| match child {
        ValueOrContainer::Container(Container::Map(node)) => collect_text(&node, texts),
        ValueOrContainer::Container(Container::Text(text)) => texts.push(text),
        _ => {}
    });
}

fn resolve_boundary(doc: &LoroDoc, encoded: Option<&str>) -> Option<(loro::ContainerID, usize)> {
    let mut bytes = [0; 512];
    let bytes = Encoding::B64
        .decode(encoded?.trim_end_matches('='), &mut bytes)
        .ok()?;
    let cursor = Cursor::decode(bytes).ok()?;
    let resolved = doc.get_cursor_pos(&cursor).ok()?;
    // A live left-affine cursor references the character before the boundary.
    let pos = resolved.current.pos
        + usize::from(
            resolved.update.is_none() && cursor.id.is_some() && cursor.side == Side::Left,
        );
    Some((cursor.container, pos))
}

pub(crate) fn safe_filename(raw: &str) -> String {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe = name
        .chars()
        .take(160)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    let safe = safe.trim_matches('.');
    if safe.is_empty() {
        "file".into()
    } else {
        safe.into()
    }
}
