use loro::{Container, LoroDoc, LoroList, LoroMap, LoroText, ValueOrContainer};
use paraph_core::{
    configure_loro_styles, diff_prosemirror_versions, export_prosemirror_json,
    import_prosemirror_json, validate_doc_schema, ViewProjection, CHILDREN_KEY, ROOT_DOC_KEY,
};
use serde_json::Value;

use super::history::crdt_storage;
use crate::error::ServerError;

pub(super) fn apply_saved_blocks(doc: &LoroDoc, saved_json: &[u8]) -> Result<(), ServerError> {
    configure_loro_styles(doc);
    let current_json = export_prosemirror_json(doc, ViewProjection::Full)?;
    let current: Value = serde_json::from_slice(&current_json).map_err(crdt_storage)?;
    let saved: Value = serde_json::from_slice(saved_json).map_err(crdt_storage)?;

    let source = LoroDoc::new();
    import_prosemirror_json(&source, saved_json)?;
    let old_blocks = children(doc)?;
    let new_blocks = children(&source)?;
    let old_len = old_blocks.len();
    let new_len = new_blocks.len();

    let mut index = 0;
    for block in diff_prosemirror_versions(&current_json, saved_json, &[])? {
        // The diff normalizes an empty document to an empty paragraph.
        let old = block.old_index.filter(|&i| i < old_len);
        let new = block.new_index.filter(|&i| i < new_len);
        if old
            .zip(new)
            .is_some_and(|(old, new)| current["content"][old] == saved["content"][new])
        {
            index += 1;
            continue;
        }
        if old.is_some() {
            old_blocks.delete(index, 1).map_err(crdt_storage)?;
        }
        if let Some(new) = new {
            let Some(ValueOrContainer::Container(source)) = new_blocks.get(new) else {
                return Err(ServerError::Storage(
                    "restore block has no container".into(),
                ));
            };
            let destination = old_blocks
                .insert_container(index, empty_container(&source)?)
                .map_err(crdt_storage)?;
            copy_container(&source, &destination)?;
            index += 1;
        }
    }
    validate_doc_schema(doc).map_err(crdt_storage)?;
    doc.commit();
    Ok(())
}

fn children(doc: &LoroDoc) -> Result<LoroList, ServerError> {
    match doc.get_map(ROOT_DOC_KEY).get(CHILDREN_KEY) {
        Some(ValueOrContainer::Container(Container::List(list))) => Ok(list),
        _ => Err(ServerError::Storage(
            "restore document has no children list".into(),
        )),
    }
}

fn empty_container(container: &Container) -> Result<Container, ServerError> {
    match container {
        Container::Map(_) => Ok(Container::Map(LoroMap::new())),
        Container::List(_) => Ok(Container::List(LoroList::new())),
        Container::Text(_) => Ok(Container::Text(LoroText::new())),
        _ => Err(ServerError::Storage(
            "unexpected container in saved block".into(),
        )),
    }
}

fn copy_container(source: &Container, destination: &Container) -> Result<(), ServerError> {
    match (source, destination) {
        (Container::Map(source), Container::Map(destination)) => {
            let mut entries = Vec::new();
            source.for_each(|key, value| entries.push((key.to_owned(), value)));
            for (key, value) in entries {
                match value {
                    ValueOrContainer::Value(value) => {
                        destination.insert(&key, value).map_err(crdt_storage)?
                    }
                    ValueOrContainer::Container(child) => {
                        let target = destination
                            .insert_container(&key, empty_container(&child)?)
                            .map_err(crdt_storage)?;
                        copy_container(&child, &target)?;
                    }
                }
            }
        }
        (Container::List(source), Container::List(destination)) => {
            for value in (0..source.len()).filter_map(|index| source.get(index)) {
                match value {
                    ValueOrContainer::Value(value) => {
                        destination.push(value).map_err(crdt_storage)?
                    }
                    ValueOrContainer::Container(child) => {
                        let target = destination
                            .push_container(empty_container(&child)?)
                            .map_err(crdt_storage)?;
                        copy_container(&child, &target)?;
                    }
                }
            }
        }
        (Container::Text(source), Container::Text(destination)) => {
            destination
                .apply_delta(&source.to_delta())
                .map_err(crdt_storage)?;
        }
        _ => {
            return Err(ServerError::Storage(
                "restore container types differ".into(),
            ))
        }
    }
    Ok(())
}
