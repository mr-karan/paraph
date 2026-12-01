pub(crate) mod zip;

use loro::{ExportMode, LoroDoc};
use paraph_core::{
    configure_loro_styles, init_empty_doc, project_markdown, CoreError, MarkdownExportMode,
};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::DbStore;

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

pub(crate) fn bundle_documents(doc: &LoroDoc) -> Result<[(&'static str, Vec<u8>); 3], ServerError> {
    let baseline = project_markdown(doc, MarkdownExportMode::AcceptedBaseline)?.markdown;
    let critic = project_markdown(doc, MarkdownExportMode::CriticMarkup)?.markdown;
    let snapshot = doc
        .export(ExportMode::Snapshot)
        .map_err(CoreError::Encode)?;
    Ok([
        ("document.md", baseline.into_bytes()),
        ("document.critic.md", critic.into_bytes()),
        ("document.loro", snapshot),
    ])
}

pub(crate) async fn threads_json(store: &DbStore, id: Uuid) -> Result<Vec<u8>, ServerError> {
    let threads = store.list_comments(id, None).await?;
    serde_json::to_vec(&threads.comments).map_err(|err| CoreError::Json(err).into())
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
