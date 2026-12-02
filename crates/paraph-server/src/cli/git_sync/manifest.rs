//! `.paraph-sync.json`: the documents a repository tracks and the file hash each side last agreed on.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::worktree::{guard, is_readme, read_text};
use super::{fail, ServerError};

pub(super) const MANIFEST: &str = ".paraph-sync.json";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) doc_id: Uuid,
    pub(super) slug: String,
    pub(super) path: String,
    pub(super) last_synced_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_pulled_hash: Option<String>,
    // When the latest pull was noncanonical, did sync also observe the canonical bytes?
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) canonical_observed: bool,
    pub(super) updated_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    scope: String,
    docs: Vec<Entry>,
}

/// Loads the work tree's manifest, which must belong to `scope`.
pub(super) fn load(repo: &Path, scope: &str) -> Result<Vec<Entry>, ServerError> {
    let Some(text) = read_text(repo, MANIFEST)? else {
        return Ok(Vec::new());
    };
    let (found, entries) = parse(repo, &text)?;
    if found != scope {
        return Err(fail(format!(
            "{MANIFEST} tracks scope '{found}', not '{scope}'. Sync each scope into its own repository"
        )));
    }
    Ok(entries)
}

/// Parses and validates a manifest, returning its scope and entries.
pub(super) fn parse(repo: &Path, text: &str) -> Result<(String, Vec<Entry>), ServerError> {
    let manifest: Manifest =
        serde_json::from_str(text).map_err(|err| fail(format!("{MANIFEST} is invalid: {err}")))?;
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(fail(format!(
            "{MANIFEST} has schemaVersion {}; this paraph supports {SCHEMA_VERSION}",
            manifest.schema_version
        )));
    }
    let mut paths = HashSet::new();
    let mut docs = HashSet::new();
    for entry in &manifest.docs {
        let invalid = |reason: &str| fail(format!("{MANIFEST} entry '{}' {reason}", entry.path));
        if !entry.path.ends_with(".md") || is_readme(&entry.path) {
            return Err(invalid("must name a Markdown document other than a README"));
        }
        guard(repo, &entry.path)?;
        if !paths.insert(entry.path.as_str()) {
            return Err(invalid("is listed twice"));
        }
        if !docs.insert(entry.doc_id) {
            return Err(invalid("repeats a docId"));
        }
    }
    Ok((manifest.scope, manifest.docs))
}

/// The manifest file's text for `entries`, sorted by path. Entries that [`parse`] would reject
/// as duplicates fail here instead, so a sync never writes a manifest the next run refuses.
pub(super) fn render(scope: &str, entries: &mut [Entry]) -> Result<String, ServerError> {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut docs = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 && entries[index - 1].path == entry.path || !docs.insert(entry.doc_id) {
            return Err(fail(format!(
                "refusing to write {MANIFEST}: entry '{}' would be listed twice",
                entry.path
            )));
        }
    }
    let manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        scope: scope.to_owned(),
        docs: entries.to_vec(),
    };
    let mut text = serde_json::to_string_pretty(&manifest)
        .map_err(|err| fail(format!("encode {MANIFEST}: {err}")))?;
    text.push('\n');
    Ok(text)
}
