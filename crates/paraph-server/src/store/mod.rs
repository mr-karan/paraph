pub mod postgres;
pub mod sqlite;

use std::collections::HashSet;

use loro::{ExportMode, LoroDoc};
use paraph_core::{init_empty_doc, project_markdown, MarkdownExportMode};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::postgres::PgStore;
use crate::store::sqlite::SqliteStore;

/// Deterministic workspace owner seeded idempotently until OIDC auth lands in Milestone 3.
pub const DEFAULT_OWNER_ID: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0001);
pub const DEFAULT_OWNER_EMAIL: &str = "local@paraph.local";
pub const DEFAULT_OWNER_NAME: &str = "Workspace Owner";
pub const DEFAULT_OWNER_COLOR_INDEX: i16 = 0;

pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_TAGS_COUNT: usize = 20;
pub const MAX_TAG_CHARS: usize = 32;
pub const MAX_SLUG_CHARS: usize = 128;
pub const DEFAULT_LIST_LIMIT: u32 = 50;
pub const MAX_LIST_LIMIT: u32 = 100;
pub const MAX_SEARCH_QUERY_CHARS: usize = 256;
pub const MAX_SEARCH_TOKENS: usize = 16;
const EXCERPT_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Draft,
    InReview,
    Approved,
    ApprovedOutdated,
    ChangesRequested,
}

impl ReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::ApprovedOutdated => "approved_outdated",
            Self::ChangesRequested => "changes_requested",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DocStatusFilter {
    #[default]
    All,
    Draft,
    InReview,
    Approved,
    ApprovedOutdated,
    ChangesRequested,
    Trash,
}

impl DocStatusFilter {
    pub fn parse(raw: &str) -> Result<Self, ServerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "draft" => Ok(Self::Draft),
            "in_review" => Ok(Self::InReview),
            "approved" => Ok(Self::Approved),
            "approved_outdated" => Ok(Self::ApprovedOutdated),
            "changes_requested" => Ok(Self::ChangesRequested),
            "trash" => Ok(Self::Trash),
            other => Err(ServerError::InvalidInput {
                code: "INVALID_STATUS",
                message: format!(
                    "unsupported status filter '{other}'; expected all, draft, in_review, approved, approved_outdated, changes_requested, or trash"
                ),
            }),
        }
    }

    pub fn review_status_filter(self) -> Option<&'static str> {
        match self {
            Self::All | Self::Trash => None,
            Self::Draft => Some("draft"),
            Self::InReview => Some("in_review"),
            Self::Approved => Some("approved"),
            Self::ApprovedOutdated => Some("approved_outdated"),
            Self::ChangesRequested => Some("changes_requested"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocRecord {
    pub id: Uuid,
    pub slug: String,
    pub title: String,
    pub tags: Vec<String>,
    pub review_status: String,
    pub restore_epoch: i64,
    pub open_suggestions_count: i32,
    pub open_comments_count: i32,
    pub excerpt: String,
    pub owner_name: String,
    pub owner_color_index: i16,
    pub created_at: String,
    pub updated_at: String,
    pub trashed_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateDocInput {
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub slug: Option<String>,
    pub owner_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct DocListQuery {
    pub q: Option<String>,
    pub status: DocStatusFilter,
    pub tag: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

impl Default for DocListQuery {
    fn default() -> Self {
        Self {
            q: None,
            status: DocStatusFilter::All,
            tag: None,
            limit: DEFAULT_LIST_LIMIT,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocListPage {
    pub items: Vec<DocRecord>,
    pub total: i64,
    pub available_tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TailUpdate {
    pub seq: i64,
    pub update_blob: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LoadedRoomState {
    pub doc_id: Uuid,
    pub snapshot_epoch: u64,
    pub restore_epoch: u64,
    pub last_seq: i64,
    pub snapshot_blob: Vec<u8>,
    pub tail_updates: Vec<TailUpdate>,
}

#[derive(Debug, Clone)]
pub struct PendingWalUpdate {
    pub actor_user_id: Option<Uuid>,
    pub actor_link_id: Option<Uuid>,
    pub actor_key: String,
    pub update_blob: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CompactionInput {
    pub doc_id: Uuid,
    pub snapshot_epoch: u64,
    pub last_seq: i64,
    pub version_vector: Vec<u8>,
    pub frontiers: Vec<u8>,
    pub shallow_since_frontiers: Option<Vec<u8>>,
    pub snapshot_blob: Vec<u8>,
    pub content_md: Option<String>,
    pub open_suggestions_count: Option<i32>,
}

#[derive(Clone)]
pub enum DbStore {
    Postgres(PgStore),
    Sqlite(SqliteStore),
}

impl DbStore {
    pub async fn connect(url: &str) -> Result<Self, ServerError> {
        let trimmed = url.trim();
        if trimmed.starts_with("sqlite:") {
            Ok(Self::Sqlite(SqliteStore::connect(trimmed).await?))
        } else if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
            Ok(Self::Postgres(PgStore::connect(trimmed).await?))
        } else {
            Err(ServerError::ConfigInvalid {
                field: "db.url",
                message: format!(
                    "unsupported database URL scheme in '{trimmed}'; expected 'sqlite:' or 'postgres://'"
                ),
            })
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Postgres(_) => "postgres",
            Self::Sqlite(_) => "sqlite",
        }
    }

    pub async fn ping(&self) -> Result<(), ServerError> {
        match self {
            Self::Postgres(store) => store.ping().await,
            Self::Sqlite(store) => store.ping().await,
        }
    }

    pub async fn create_doc(&self, input: CreateDocInput) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.create_doc(input).await,
            Self::Sqlite(store) => store.create_doc(input).await,
        }
    }

    pub async fn get_doc_by_id(&self, id: Uuid) -> Result<Option<DocRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_doc_by_id(id).await,
            Self::Sqlite(store) => store.get_doc_by_id(id).await,
        }
    }

    pub async fn get_doc_by_slug(&self, slug: &str) -> Result<Option<DocRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_doc_by_slug(slug).await,
            Self::Sqlite(store) => store.get_doc_by_slug(slug).await,
        }
    }

    pub async fn get_or_create_doc_by_slug(&self, slug: &str) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.get_or_create_doc_by_slug(slug).await,
            Self::Sqlite(store) => store.get_or_create_doc_by_slug(slug).await,
        }
    }

    pub async fn list_docs(&self, query: &DocListQuery) -> Result<DocListPage, ServerError> {
        match self {
            Self::Postgres(store) => store.list_docs(query).await,
            Self::Sqlite(store) => store.list_docs(query).await,
        }
    }

    pub async fn update_doc_meta(
        &self,
        id: Uuid,
        title: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.update_doc_meta(id, title, tags).await,
            Self::Sqlite(store) => store.update_doc_meta(id, title, tags).await,
        }
    }

    pub async fn set_review_status(
        &self,
        id: Uuid,
        status: ReviewStatus,
    ) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.set_review_status(id, status).await,
            Self::Sqlite(store) => store.set_review_status(id, status).await,
        }
    }

    pub async fn trash_doc(&self, id: Uuid) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.trash_doc(id).await,
            Self::Sqlite(store) => store.trash_doc(id).await,
        }
    }

    pub async fn restore_doc(&self, id: Uuid) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.restore_doc(id).await,
            Self::Sqlite(store) => store.restore_doc(id).await,
        }
    }

    pub async fn load_room_state(&self, doc_id: Uuid) -> Result<LoadedRoomState, ServerError> {
        match self {
            Self::Postgres(store) => store.load_room_state(doc_id).await,
            Self::Sqlite(store) => store.load_room_state(doc_id).await,
        }
    }

    pub async fn append_updates(
        &self,
        doc_id: Uuid,
        snapshot_epoch: u64,
        batch: &[PendingWalUpdate],
        content_md: Option<&str>,
        open_suggestions_count: Option<i32>,
    ) -> Result<i64, ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .append_updates(
                        doc_id,
                        snapshot_epoch,
                        batch,
                        content_md,
                        open_suggestions_count,
                    )
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .append_updates(
                        doc_id,
                        snapshot_epoch,
                        batch,
                        content_md,
                        open_suggestions_count,
                    )
                    .await
            }
        }
    }

    pub async fn compact_room_snapshot(&self, input: CompactionInput) -> Result<(), ServerError> {
        match self {
            Self::Postgres(store) => store.compact_room_snapshot(input).await,
            Self::Sqlite(store) => store.compact_room_snapshot(input).await,
        }
    }

    pub async fn count_doc_updates(&self, doc_id: Uuid) -> Result<i64, ServerError> {
        match self {
            Self::Postgres(store) => store.count_doc_updates(doc_id).await,
            Self::Sqlite(store) => store.count_doc_updates(doc_id).await,
        }
    }

    pub async fn get_doc_content_md(&self, doc_id: Uuid) -> Result<Option<String>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_doc_content_md(doc_id).await,
            Self::Sqlite(store) => store.get_doc_content_md(doc_id).await,
        }
    }
}

pub(crate) struct InitialDocSnapshot {
    pub version_vector: Vec<u8>,
    pub frontiers: Vec<u8>,
    pub snapshot_blob: Vec<u8>,
    pub content_md: String,
}

pub(crate) fn build_initial_doc_snapshot() -> Result<InitialDocSnapshot, ServerError> {
    let doc = LoroDoc::new();
    init_empty_doc(&doc)?;
    let snapshot_blob = doc
        .export(ExportMode::Snapshot)
        .map_err(paraph_core::CoreError::from)?;
    let version_vector = doc.oplog_vv().encode();
    let frontiers = doc.oplog_frontiers().encode();
    let content_md = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)?.markdown;
    Ok(InitialDocSnapshot {
        version_vector,
        frontiers,
        snapshot_blob,
        content_md,
    })
}

pub fn validate_title(raw: &str) -> Result<String, ServerError> {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_TITLE_CHARS {
        return Err(ServerError::InvalidInput {
            code: "INVALID_TITLE",
            message: format!("title must be 1..={MAX_TITLE_CHARS} characters after trimming"),
        });
    }
    Ok(trimmed.to_owned())
}

pub fn normalize_tags(raw: &[String]) -> Result<Vec<String>, ServerError> {
    let mut out = Vec::with_capacity(raw.len());
    let mut seen = HashSet::with_capacity(raw.len());
    for entry in raw {
        let trimmed = entry.trim();
        let len = trimmed.chars().count();
        if len == 0 || len > MAX_TAG_CHARS {
            return Err(ServerError::InvalidInput {
                code: "INVALID_TAGS",
                message: format!("each tag must be 1..={MAX_TAG_CHARS} characters after trimming"),
            });
        }
        if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    if out.len() > MAX_TAGS_COUNT {
        return Err(ServerError::InvalidInput {
            code: "INVALID_TAGS",
            message: format!("a document may have at most {MAX_TAGS_COUNT} tags"),
        });
    }
    Ok(out)
}

pub fn validate_slug(raw: &str) -> Result<String, ServerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SLUG_CHARS {
        return Err(ServerError::InvalidInput {
            code: "INVALID_SLUG",
            message: format!("slug must be 1..={MAX_SLUG_CHARS} characters"),
        });
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ServerError::InvalidInput {
            code: "INVALID_SLUG",
            message: "slug may only contain ASCII letters, digits, '-' and '_'".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn generate_slug(title: &str, id: Uuid) -> String {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
        if base.len() >= 48 {
            break;
        }
    }
    let trimmed = base.trim_matches('-');
    let hex = id.simple().to_string();
    let suffix = &hex[hex.len() - 8..];
    if trimmed.is_empty() {
        format!("doc-{suffix}")
    } else {
        format!("{trimmed}-{suffix}")
    }
}

pub(crate) fn title_from_slug(slug: &str) -> String {
    let words: Vec<String> = slug
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Untitled".to_owned()
    } else {
        words.join(" ").chars().take(MAX_TITLE_CHARS).collect()
    }
}

pub(crate) fn make_excerpt(content_md: &str) -> String {
    let mut collapsed = String::new();
    for line in content_md.lines() {
        let stripped = line.trim().trim_start_matches('#').trim();
        if stripped.is_empty() {
            continue;
        }
        for word in stripped.split_whitespace() {
            if !collapsed.is_empty() {
                collapsed.push(' ');
            }
            collapsed.push_str(word);
            if collapsed.chars().count() >= EXCERPT_MAX_CHARS {
                return collapsed.chars().take(EXCERPT_MAX_CHARS).collect();
            }
        }
    }
    collapsed
}

/// Formats a UTC timestamp in RFC 3339 with fixed 6-digit microseconds so SQLite TEXT
/// lexicographical ordering matches chronological ordering exactly.
pub(crate) fn format_rfc3339_utc(dt: OffsetDateTime) -> String {
    let utc = dt.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.microsecond()
    )
}

pub(crate) fn now_rfc3339_utc() -> String {
    format_rfc3339_utc(OffsetDateTime::now_utc())
}

fn tokenize_search_query(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in raw.chars().take(MAX_SEARCH_QUERY_CHARS) {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
            if tokens.len() >= MAX_SEARCH_TOKENS {
                break;
            }
        }
    }
    if !current.is_empty() && tokens.len() < MAX_SEARCH_TOKENS {
        tokens.push(current);
    }
    tokens
}

pub(crate) fn clamp_search_query(raw: &str) -> String {
    raw.chars().take(MAX_SEARCH_QUERY_CHARS).collect()
}

/// Converts arbitrary user search input into a bounded, safe SQLite FTS5 MATCH expression by
/// splitting on non-alphanumeric separators and quoting every token with prefix matching.
pub(crate) fn build_sqlite_fts_query(raw: &str) -> Option<String> {
    let tokens = tokenize_search_query(raw);
    if tokens.is_empty() {
        return None;
    }

    let expr = tokens
        .into_iter()
        .map(|tok| format!("\"{tok}\"*"))
        .collect::<Vec<_>>()
        .join(" ");
    Some(expr)
}

/// Converts arbitrary user search input into a bounded, safe PostgreSQL `to_tsquery` prefix
/// expression (`'tok1':* & 'tok2':*`) so live partial-word typing matches SQLite FTS5 parity.
pub(crate) fn build_postgres_fts_query(raw: &str) -> Option<String> {
    let tokens = tokenize_search_query(raw);
    if tokens.is_empty() {
        return None;
    }

    let expr = tokens
        .into_iter()
        .map(|tok| format!("'{tok}':*"))
        .collect::<Vec<_>>()
        .join(" & ");
    Some(expr)
}

pub(crate) fn clamp_list_limit(limit: u32) -> i64 {
    i64::from(limit.clamp(1, MAX_LIST_LIMIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_and_postgres_fts_queries_neutralize_punctuation_and_enforce_bounds() {
        assert_eq!(
            build_sqlite_fts_query(r#"foo-bar "baz" OR (test): *"#).as_deref(),
            Some(r#""foo"* "bar"* "baz"* "OR"* "test"*"#)
        );
        assert_eq!(build_sqlite_fts_query("--- *** () \""), None);
        assert_eq!(build_sqlite_fts_query("   "), None);

        assert_eq!(
            build_postgres_fts_query(r#"foo-bar 'baz' & (test): !|*"#).as_deref(),
            Some("'foo':* & 'bar':* & 'baz':* & 'test':*")
        );
        assert_eq!(build_postgres_fts_query("--- *** () ' & | !"), None);
        assert_eq!(build_postgres_fts_query("   "), None);

        // Enforce 16-token cap.
        let many_tokens = (0..30)
            .map(|i| format!("tok{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let pg_expr = build_postgres_fts_query(&many_tokens).unwrap();
        assert_eq!(pg_expr.split(" & ").count(), MAX_SEARCH_TOKENS);
        let sq_expr = build_sqlite_fts_query(&many_tokens).unwrap();
        assert_eq!(sq_expr.split_whitespace().count(), MAX_SEARCH_TOKENS);

        // Enforce 256-char cap.
        let long_query = format!("{} tailtoken", "a".repeat(300));
        let pg_long = build_postgres_fts_query(&long_query).unwrap();
        assert!(!pg_long.contains("tailtoken"));
        assert_eq!(pg_long.len(), MAX_SEARCH_QUERY_CHARS + 4); // '' + :*
    }

    #[test]
    fn validates_titles_tags_and_slugs() {
        assert_eq!(validate_title("  RFC-012  ").unwrap(), "RFC-012");
        assert!(validate_title("   ").is_err());
        assert!(validate_title(&"a".repeat(201)).is_err());

        let tags =
            normalize_tags(&[" rfc ".to_owned(), "storage".to_owned(), "rfc".to_owned()]).unwrap();
        assert_eq!(tags, vec!["rfc", "storage"]);
        assert!(normalize_tags(&["".to_owned()]).is_err());
        assert!(normalize_tags(&["x".repeat(33)]).is_err());

        assert_eq!(validate_slug("rfc-012_v1").unwrap(), "rfc-012_v1");
        assert!(validate_slug("bad/slug").is_err());
        assert!(validate_slug("").is_err());
    }
}
