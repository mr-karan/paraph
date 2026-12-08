use std::collections::HashMap;
use std::io::Read;

use loro::{Container, ContainerTrait, LoroDoc, ValueOrContainer, ID};
use paraph_core::{
    compute_frontiers_attestation_hash, diff_prosemirror_versions, export_prosemirror_json,
    project_markdown_and_summary, AuthorAttribution, DiffBlock, DiffOp, DiffSide,
    MarkdownExportMode, ViewProjection,
};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use uuid::Uuid;

use super::{DbStore, NewAuditLog};
use crate::error::ServerError;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VersionKind {
    Auto,
    Manual,
    Approval,
    Restore,
}

impl VersionKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Approval => "approval",
            Self::Restore => "restore",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VersionAuthor {
    pub(crate) actor_key: String,
    pub(crate) name: String,
    pub(crate) color_index: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BlockAuthor {
    pub(crate) block_index: Option<usize>,
    pub(crate) block_id: Option<String>,
    #[serde(flatten)]
    pub(crate) author: VersionAuthor,
}

#[derive(Default, Clone)]
pub(crate) struct BlockAuthors {
    by_block: HashMap<String, VersionAuthor>,
    last_editor: Option<VersionAuthor>,
}

impl BlockAuthors {
    pub(crate) fn from_summary(summary: Vec<BlockAuthor>) -> Self {
        let mut authors = Self::default();
        for entry in summary {
            if let Some(id) = entry.block_id {
                authors.by_block.insert(id, entry.author);
            } else if entry.block_index.is_none() {
                authors.last_editor = Some(entry.author);
            }
        }
        authors
    }

    fn blocks(doc: &LoroDoc) -> Vec<loro::ContainerID> {
        let root = doc.get_map("doc");
        let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children")
        else {
            return Vec::new();
        };
        (0..children.len())
            .filter_map(|index| match children.get(index) {
                Some(ValueOrContainer::Container(Container::Map(block))) => Some(block.id()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn record(
        &mut self,
        doc: &LoroDoc,
        status: &loro::ImportStatus,
        author: &VersionAuthor,
    ) {
        if !status.success.is_empty() {
            self.last_editor = Some(author.clone());
        }
        for (&peer, &(start, end)) in status.success.iter() {
            let Ok(containers) =
                doc.try_get_changed_containers_in(ID::new(peer, start), (end - start) as usize)
            else {
                continue;
            };
            for container in containers {
                let Some(path) = doc.get_path_to_container(&container) else {
                    continue;
                };
                // Loro paths include the root and pair each index with the child it reaches.
                if let [(_, loro::Index::Key(root)), (_, loro::Index::Key(children)), (block, loro::Index::Seq(_)), ..] =
                    path.as_slice()
                {
                    if root.as_ref() == "doc" && children.as_ref() == "children" {
                        self.by_block.insert(block.to_string(), author.clone());
                    }
                }
            }
        }
    }

    pub(crate) fn retain_current(&mut self, doc: &LoroDoc) {
        let blocks: std::collections::HashSet<_> = Self::blocks(doc)
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        self.by_block.retain(|id, _| blocks.contains(id));
    }

    fn summary(&self, doc: &LoroDoc) -> Vec<BlockAuthor> {
        let mut blocks: Vec<_> = Self::blocks(doc)
            .into_iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let id = id.to_string();
                Some(BlockAuthor {
                    block_index: Some(index),
                    author: self.by_block.get(&id)?.clone(),
                    block_id: Some(id),
                })
            })
            .collect();
        if let Some(author) = &self.last_editor {
            blocks.push(BlockAuthor {
                block_index: None,
                block_id: None,
                author: author.clone(),
            });
        }
        blocks
    }
}

pub(crate) struct VersionContent {
    pub(crate) pm_json: Vec<u8>,
    pub(crate) markdown: String,
    pub(crate) authors: Vec<BlockAuthor>,
    pub(crate) open_suggestions: i32,
}

impl VersionContent {
    pub(crate) fn capture(doc: &LoroDoc, authors: &BlockAuthors) -> Result<Self, ServerError> {
        let (projected, summary) =
            project_markdown_and_summary(doc, MarkdownExportMode::AcceptedBaseline)?;
        Ok(Self {
            pm_json: export_prosemirror_json(doc, ViewProjection::Full)?,
            markdown: projected.markdown,
            authors: authors.summary(doc),
            open_suggestions: summary.open_suggestion_count as i32,
        })
    }

    pub(crate) fn diff(
        old_json: &[u8],
        new_json: &[u8],
        new_authors: &[BlockAuthor],
        created_by: Option<&VersionAuthor>,
    ) -> Result<Vec<DiffBlock>, ServerError> {
        let attribution = |block_index, side, author: &VersionAuthor| AuthorAttribution {
            block_index,
            side,
            author_id: author.actor_key.clone(),
            author_name: author.name.clone(),
        };
        let by_block: HashMap<_, _> = new_authors
            .iter()
            .filter_map(|entry| Some((entry.block_index?, &entry.author)))
            .collect();
        let authors: Vec<_> = by_block
            .iter()
            .map(|(&index, author)| attribution(index, DiffSide::New, author))
            .collect();
        let last_editor = new_authors
            .iter()
            .find(|entry| entry.block_index.is_none() && entry.block_id.is_none())
            .map(|entry| &entry.author);
        let mut blocks = diff_prosemirror_versions(old_json, new_json, &authors)?;
        for block in &mut blocks {
            if let Some(old_index) = block.old_index {
                let editor = block
                    .new_index
                    .and_then(|index| by_block.get(&index).copied())
                    .or(last_editor)
                    .or(created_by);
                for segment in block
                    .segments
                    .iter_mut()
                    .filter(|segment| segment.op == DiffOp::Delete)
                {
                    segment.author =
                        editor.map(|author| attribution(old_index, DiffSide::Old, author));
                }
            }
        }
        Ok(blocks)
    }
}

pub(crate) struct NewVersion {
    pub(crate) id: Uuid,
    pub(crate) kind: VersionKind,
    pub(crate) label: Option<String>,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) created_by_token_id: Option<Uuid>,
    pub(crate) snapshot_epoch: i64,
    pub(crate) version_vector: Vec<u8>,
    pub(crate) frontiers: Vec<u8>,
    pub(crate) frontiers_hash: [u8; 32],
    pub(crate) pm_json_zstd: Vec<u8>,
    pub(crate) content_md_zstd: Vec<u8>,
    pub(crate) authors_summary: Vec<BlockAuthor>,
}

impl NewVersion {
    pub(crate) fn capture(
        doc: &LoroDoc,
        snapshot_epoch: u64,
        kind: VersionKind,
        label: Option<String>,
        created_by: Option<Uuid>,
        created_by_token_id: Option<Uuid>,
        content: &VersionContent,
    ) -> Result<Self, ServerError> {
        let frontiers = doc.oplog_frontiers().encode();
        Ok(Self {
            id: Uuid::now_v7(),
            kind,
            label,
            created_by,
            created_by_token_id,
            snapshot_epoch: snapshot_epoch as i64,
            version_vector: doc.oplog_vv().encode(),
            frontiers_hash: compute_frontiers_attestation_hash(&frontiers, &content.pm_json),
            frontiers,
            pm_json_zstd: compress(&content.pm_json)?,
            content_md_zstd: compress(content.markdown.as_bytes())?,
            authors_summary: content.authors.clone(),
        })
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VersionSummary {
    pub(crate) id: String,
    version_num: i32,
    label: Option<String>,
    kind: String,
    snapshot_epoch: i64,
    pub(crate) authors_summary: Json<Vec<BlockAuthor>>,
    created_by: Option<String>,
    created_by_token_id: Option<String>,
    created_by_agent_name: Option<String>,
    created_at: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct StoredVersion {
    #[sqlx(flatten)]
    pub(crate) summary: VersionSummary,
    pub(crate) frontiers: Vec<u8>,
    pm_json_zstd: Vec<u8>,
    content_md_zstd: Vec<u8>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VersionDetail {
    #[serde(flatten)]
    summary: VersionSummary,
    pm_json: serde_json::Value,
    markdown: String,
}

impl StoredVersion {
    pub(crate) fn pm_json(&self, max_doc_bytes: usize) -> Result<Vec<u8>, ServerError> {
        decompress(&self.pm_json_zstd, max_doc_bytes)
    }

    pub(crate) fn authors(&self) -> &[BlockAuthor] {
        &self.summary.authors_summary
    }

    pub(crate) fn into_detail(self, max_doc_bytes: usize) -> Result<VersionDetail, ServerError> {
        let pm_json = serde_json::from_slice(&self.pm_json(max_doc_bytes)?)
            .map_err(|err| ServerError::Storage(format!("invalid version JSON: {err}")))?;
        let markdown = String::from_utf8(decompress(&self.content_md_zstd, max_doc_bytes)?)
            .map_err(|err| ServerError::Storage(format!("invalid version Markdown: {err}")))?;
        Ok(VersionDetail {
            summary: self.summary,
            pm_json,
            markdown,
        })
    }
}

pub(crate) enum CompactionVersion {
    Auto(NewVersion),
    Restore {
        version: NewVersion,
        audit: NewAuditLog,
    },
}

impl DbStore {
    pub(crate) async fn list_versions(
        &self,
        doc_id: Uuid,
        before: Option<i32>,
    ) -> Result<Vec<VersionSummary>, ServerError> {
        match self {
            Self::Sqlite(s) => s.list_versions(doc_id, before).await,
            Self::Postgres(s) => s.list_versions(doc_id, before).await,
        }
    }

    pub(crate) async fn get_version(
        &self,
        doc_id: Uuid,
        id: Uuid,
    ) -> Result<StoredVersion, ServerError> {
        let version = match self {
            Self::Sqlite(s) => s.get_version(doc_id, id).await?,
            Self::Postgres(s) => s.get_version(doc_id, id).await?,
        };
        version.ok_or_else(|| ServerError::NotFound {
            code: "VERSION_NOT_FOUND",
            message: format!("version '{id}' was not found"),
        })
    }

    pub(crate) async fn version_creator(
        &self,
        version: &StoredVersion,
    ) -> Result<Option<VersionAuthor>, ServerError> {
        let Some(id) = version
            .summary
            .created_by
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Ok(None);
        };
        if let (Some(token_id), Some(name)) = (
            &version.summary.created_by_token_id,
            &version.summary.created_by_agent_name,
        ) {
            let actor_key = crate::auth::token_actor_key(id, token_id);
            let color_index = crate::auth::token_color_index(&actor_key) as u8;
            return Ok(Some(VersionAuthor {
                actor_key,
                name: name.clone(),
                color_index,
            }));
        }
        Ok(self.get_user_by_id(id).await?.map(|user| VersionAuthor {
            actor_key: format!("user:{id}"),
            name: user.display_name,
            color_index: user.color_index as u8,
        }))
    }

    pub(crate) async fn create_version(
        &self,
        doc_id: Uuid,
        version: NewVersion,
        only_changed: bool,
    ) -> Result<VersionSummary, ServerError> {
        match self {
            Self::Sqlite(s) => s.create_version(doc_id, version, only_changed).await,
            Self::Postgres(s) => s.create_version(doc_id, version, only_changed).await,
        }
    }

    pub(crate) async fn compact_with_version(
        &self,
        input: super::CompactionInput,
        version: Option<CompactionVersion>,
        cursor_doc: Option<&LoroDoc>,
    ) -> Result<Option<VersionSummary>, ServerError> {
        match self {
            Self::Sqlite(s) => s.compact_with_version(input, version, cursor_doc).await,
            Self::Postgres(s) => s.compact_with_version(input, version, cursor_doc).await,
        }
    }
}

fn compress(value: &[u8]) -> Result<Vec<u8>, ServerError> {
    zstd::stream::encode_all(value, 3)
        .map_err(|err| ServerError::Storage(format!("compress version: {err}")))
}

pub(super) fn decompress(value: &[u8], max_doc_bytes: usize) -> Result<Vec<u8>, ServerError> {
    let decoder = zstd::stream::read::Decoder::new(value)
        .map_err(|err| ServerError::Storage(format!("open compressed version: {err}")))?;
    let mut output = Vec::new();
    // The CRDT limit defaults to 16 MiB. JSON can expand beyond the binary snapshot.
    let limit = max_doc_bytes.saturating_mul(4).max(16 * 1024 * 1024) as u64;
    decoder
        .take(limit.saturating_add(1))
        .read_to_end(&mut output)
        .map_err(|err| ServerError::Storage(format!("decompress version: {err}")))?;
    if output.len() as u64 > limit {
        return Err(ServerError::Storage(format!(
            "decompressed version exceeds {limit} bytes"
        )));
    }
    Ok(output)
}

pub(super) fn history_error(context: &'static str) -> impl FnOnce(sqlx::Error) -> ServerError {
    move |source| ServerError::DbQuery { context, source }
}
