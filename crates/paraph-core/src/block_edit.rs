use crate::schema::{block_suggestion, insert_pm_node, node_children, ROOT_DOC_KEY};
use crate::suggest::has_pending_descendants;
use crate::CoreError;
use loro::{CommitOptions, Container, LoroDoc, ValueOrContainer};
use serde_json::json;

/// Evidence from the editor, outside the Loro document. Comments take
/// precedence over presence. The core checks suggestions independently.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BlockProtection {
    Plain,
    RemoteCursor,
    Comment,
}

/// LoroList copies attached containers on insertion. Reinsert one block unless
/// its annotations or a remote cursor make the other side safer to recreate.
/// A missing destination deletes the block.
pub fn edit_block(
    doc: &LoroDoc,
    index: usize,
    target: Option<usize>,
    selected: BlockProtection,
    crossed: BlockProtection,
) -> Result<(), CoreError> {
    let stale = || CoreError::InvalidInput("The block is no longer available.".into());
    let list = node_children(&doc.get_map(ROOT_DOC_KEY)).ok_or_else(stale)?;
    let at = |i| match list.get(i) {
        Some(ValueOrContainer::Container(Container::Map(block))) => Ok(block),
        _ => Err(stale()),
    };
    let blocked =
        || CoreError::InvalidInput("This change would detach a comment or suggestion.".into());
    let block = at(index)?;
    // A structural proposal may be part of a contiguous replacement group.
    if block_suggestion(&block).is_some() {
        return Err(blocked());
    }
    let annotated = selected == BlockProtection::Comment || has_pending_descendants(&block);
    let mut range = index..index + 1;
    let mut insert = target;
    if let Some(i) = target {
        if i >= list.len() {
            return Err(stale());
        }
        if i == index {
            return Ok(());
        }
        let boundary = if i < index { i } else { i + 1 };
        if boundary > 0
            && boundary < list.len()
            && block_suggestion(&at(boundary - 1)?).is_some()
            && block_suggestion(&at(boundary)?).is_some()
        {
            return Err(blocked());
        }
        // If both sides have a cursor, copying just the selected block
        // minimizes the number of new IDs. Annotations always take priority.
        if annotated
            || (selected == BlockProtection::RemoteCursor && crossed == BlockProtection::Plain)
        {
            let siblings = if i < index {
                i..index
            } else {
                index + 1..i + 1
            };
            let mut protected = crossed == BlockProtection::Comment;
            for j in siblings.clone() {
                let sibling = at(j)?;
                if block_suggestion(&sibling).is_some() || has_pending_descendants(&sibling) {
                    protected = true;
                    break;
                }
            }
            if !protected {
                range = siblings;
                insert = Some(if i < index { i + 1 } else { index });
            } else if annotated {
                return Err(blocked());
            }
        }
    } else if annotated {
        return Err(blocked());
    }

    let copies = range.clone().map(at).collect::<Result<Vec<_>, _>>()?;
    list.delete(range.start, range.len())?;
    if let Some(insert) = insert {
        for (offset, copy) in copies.into_iter().enumerate() {
            list.insert_container(insert + offset, copy)?;
        }
    } else if list.is_empty() {
        insert_pm_node(&list, 0, &json!({"type": "paragraph"}))?;
    }
    doc.commit_with(CommitOptions::new().origin("blockEdit"));
    Ok(())
}
