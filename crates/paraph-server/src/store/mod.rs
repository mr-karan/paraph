macro_rules! database {
    ($store:expr, $sqlite_pool:ident, |$pool:ident, $id:ident, $now:ident $(,$ts:ident)?| $body:block) => {{
        match $store {
            DbStore::Postgres(db) => {
                let $pool = &db.pool;
                let $id = |id: Uuid| id;
                let $now = time::OffsetDateTime::now_utc; $(let $ts=|v:time::OffsetDateTime|v;)?
                $body
            }
            DbStore::Sqlite(db) => {
                let $pool = &db.$sqlite_pool;
                let $id = |id: Uuid| id.to_string();
                let $now = super::now_rfc3339_utc; $(let $ts=super::format_rfc3339_utc;)?
                $body
            }
        }
    }};
}

pub(crate) mod approvals;
pub(crate) mod attachments;
pub mod comments;
mod demo;
pub(crate) mod folders;
pub(crate) mod links;
pub(crate) mod notifications;
pub(crate) mod teams;
pub(crate) mod templates;
pub mod tokens;
pub(crate) mod webhooks;
pub(crate) fn team_db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "team operation",
        source,
    }
}
pub mod postgres;
pub mod sqlite;
pub mod sync;
pub(crate) mod versions;

use std::collections::HashSet;

use loro::{ExportMode, LoroDoc};
use paraph_core::{init_empty_doc, project_markdown, MarkdownExportMode, Role};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

use crate::error::ServerError;
use crate::store::postgres::PgStore;
use crate::store::sqlite::SqliteStore;

/// Deterministic workspace owner seeded idempotently for dev_open_access mode.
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
pub const DEFAULT_AUDIT_LIMIT: u32 = 100;
pub const MAX_AUDIT_LIMIT: u32 = 1000;
pub const MAX_USER_SEARCH_LIMIT: u32 = 20;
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
    fn parse(raw: &str) -> Result<Self, ServerError> {
        match raw {
            "draft" => Ok(Self::Draft),
            "in_review" => Ok(Self::InReview),
            "approved" => Ok(Self::Approved),
            "approved_outdated" => Ok(Self::ApprovedOutdated),
            "changes_requested" => Ok(Self::ChangesRequested),
            _ => Err(ServerError::Storage(format!(
                "invalid review status '{raw}'"
            ))),
        }
    }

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
pub struct UserRecord {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: i16,
    pub is_instance_admin: bool,
    #[serde(skip_serializing, default)]
    pub oidc_issuer: Option<String>,
    #[serde(skip_serializing, default)]
    pub oidc_subject: Option<String>,
}

impl UserRecord {
    pub fn is_oidc_user(&self) -> bool {
        self.oidc_issuer.is_some() && self.oidc_subject.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct SessionUserRecord {
    pub user: UserRecord,
    pub slid: bool,
    pub session_expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocRecord {
    pub team_id: Option<Uuid>,
    pub team_slug: Option<String>,
    pub team_name: Option<String>,
    pub id: Uuid,
    pub slug: String,
    pub title: String,
    pub tags: Vec<String>,
    pub review_status: String,
    pub restore_epoch: i64,
    pub open_suggestions_count: i32,
    pub open_comments_count: i32,
    pub excerpt: String,
    pub owner_id: Uuid,
    pub owner_name: String,
    pub owner_color_index: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_role: Option<Role>,
    pub created_at: String,
    pub updated_at: String,
    pub trashed_at: Option<String>,
    pub folder_id: Option<Uuid>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateDocInput {
    pub team_id: Option<Uuid>,
    pub folder_id: Option<Uuid>,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub slug: Option<String>,
    pub owner_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct DocListQuery {
    pub token_doc_id: Option<Uuid>,
    pub token_team_id: Option<Uuid>,
    pub team_id: Option<Uuid>,
    pub personal: bool,
    pub q: Option<String>,
    pub status: DocStatusFilter,
    pub tag: Option<String>,
    pub limit: u32,
    pub offset: u32,
    /// When `Some`, restricts results to documents owned by or explicitly shared with `user_id`.
    pub user_id: Option<Uuid>,
    pub folder: FolderFilter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FolderFilter {
    #[default]
    Any,
    Unfiled,
    In(Uuid),
    Within(Uuid),
}

impl Default for DocListQuery {
    fn default() -> Self {
        Self {
            q: None,
            token_doc_id: None,
            token_team_id: None,
            team_id: None,
            personal: false,
            status: DocStatusFilter::All,
            tag: None,
            limit: DEFAULT_LIST_LIMIT,
            offset: 0,
            user_id: None,
            folder: FolderFilter::Any,
        }
    }
}

/// Metadata edits applied in one transaction. `folder` distinguishes "leave unchanged" (`None`)
/// from "move to root" (`Some(None)`).
#[derive(Debug, Clone, Default)]
pub(crate) struct DocMetaChanges {
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
    pub trashed: Option<bool>,
    pub folder: Option<Option<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocListPage {
    pub items: Vec<DocRecord>,
    pub total: i64,
    pub available_tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocMemberRecord {
    pub doc_id: Uuid,
    pub user_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: i16,
    pub role: Role,
    pub is_owner: bool,
    pub created_at: String,
}

impl DocMemberRecord {
    fn owner(doc: DocRecord, user: UserRecord) -> Self {
        Self {
            doc_id: doc.id,
            user_id: user.id,
            email: user.email,
            display_name: user.display_name,
            avatar_url: user.avatar_url,
            color_index: user.color_index,
            role: Role::Owner,
            is_owner: true,
            created_at: doc.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareLinkRecord {
    pub id: Uuid,
    pub doc_id: Uuid,
    pub label: String,
    pub role: Role,
    pub require_login: bool,
    pub has_password: bool,
    pub expires_at: Option<String>,
    pub max_uses: Option<i32>,
    pub use_count: i32,
    pub created_by: Uuid,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ShareLinkLookup {
    pub id: Uuid,
    pub doc_id: Uuid,
    pub doc_slug: String,
    pub doc_trashed: bool,
    pub label: String,
    pub role: Role,
    pub require_login: bool,
    pub password_hash: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<i32>,
    pub use_count: i32,
    pub revoked_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone)]
pub struct ShareLinkGrantLookup {
    pub share_link_id: Uuid,
    pub doc_id: Uuid,
    pub doc_trashed: bool,
    pub anon_id: String,
    pub grant_expires_at: Option<OffsetDateTime>,
    pub label: String,
    pub role: Role,
    pub require_login: bool,
    pub link_expires_at: Option<OffsetDateTime>,
    pub revoked_at: Option<OffsetDateTime>,
}

pub fn min_opt_time(
    a: Option<OffsetDateTime>,
    b: Option<OffsetDateTime>,
) -> Option<OffsetDateTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

#[derive(Debug, Clone)]
pub struct CreateShareLinkInput {
    pub doc_id: Uuid,
    pub label: String,
    pub token_hash: Vec<u8>,
    pub role: Role,
    pub require_login: bool,
    pub password_hash: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<i32>,
    pub created_by: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerRoleEvaluation {
    pub role: Role,
    pub session_expires_at: Option<OffsetDateTime>,
    pub link_expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone)]
pub struct NewAuditLog {
    pub actor_token_id: Option<Uuid>,
    pub actor_user_id: Option<Uuid>,
    pub actor_link_id: Option<Uuid>,
    pub actor_anon_id: Option<String>,
    pub ip_addr: Option<String>,
    pub user_agent: Option<String>,
    pub doc_id: Option<Uuid>,
    pub action: String,
    pub metadata: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub actor_token_id: Option<Uuid>,
    pub id: i64,
    pub occurred_at: String,
    pub actor_user_id: Option<Uuid>,
    pub actor_email: Option<String>,
    pub actor_display_name: Option<String>,
    pub actor_link_id: Option<Uuid>,
    pub actor_anon_id: Option<String>,
    pub ip_addr: Option<String>,
    pub user_agent: Option<String>,
    pub doc_id: Option<Uuid>,
    pub action: String,
    pub metadata: JsonValue,
}

#[derive(Debug, Clone)]
pub struct AuditLogQuery {
    pub actor_user_id: Option<Uuid>,
    pub doc_id: Option<Uuid>,
    pub action: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

impl Default for AuditLogQuery {
    fn default() -> Self {
        Self {
            actor_user_id: None,
            doc_id: None,
            action: None,
            limit: DEFAULT_AUDIT_LIMIT,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogPage {
    pub items: Vec<AuditLogEntry>,
    pub total: i64,
}

#[derive(Debug, Clone)]
pub struct TailUpdate {
    pub seq: i64,
    pub(crate) author: versions::VersionAuthor,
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
    pub(crate) authors: Vec<versions::BlockAuthor>,
    pub(crate) review_status: ReviewStatus,
}

#[derive(Debug, Clone)]
pub struct PendingWalUpdate {
    pub actor_name: Option<String>,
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

    /// Opens an existing database for reading only: no file creation, migrations, or seeding.
    pub async fn connect_read_only(url: &str) -> Result<Self, ServerError> {
        Self::connect_existing(url, true).await
    }

    pub(crate) async fn connect_existing(url: &str, read_only: bool) -> Result<Self, ServerError> {
        let trimmed = url.trim();
        if trimmed.starts_with("sqlite:") {
            Ok(Self::Sqlite(
                SqliteStore::connect_existing(trimmed, read_only).await?,
            ))
        } else if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
            Ok(Self::Postgres(
                PgStore::connect_existing(trimmed, read_only).await?,
            ))
        } else {
            Err(ServerError::ConfigInvalid {
                field: "db.url",
                message: format!(
                    "unsupported database URL scheme in '{trimmed}'; expected 'sqlite:' or 'postgres://'"
                ),
            })
        }
    }

    /// Closes every pooled connection, letting SQLite fold its WAL back into the database file.
    pub async fn close(&self) {
        match self {
            Self::Postgres(store) => store.pool.close().await,
            Self::Sqlite(store) => {
                store.write_pool.close().await;
                store.read_pool.close().await;
            }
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

    // ---- Users & Sessions ----

    pub async fn upsert_oidc_user(
        &self,
        issuer: &str,
        subject: &str,
        email: &str,
        display_name: &str,
        avatar_url: Option<&str>,
        color_index: i16,
    ) -> Result<UserRecord, ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .upsert_oidc_user(
                        issuer,
                        subject,
                        email,
                        display_name,
                        avatar_url,
                        color_index,
                    )
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .upsert_oidc_user(
                        issuer,
                        subject,
                        email,
                        display_name,
                        avatar_url,
                        color_index,
                    )
                    .await
            }
        }
    }

    pub async fn upsert_local_admin(
        &self,
        email: &str,
        display_name: &str,
        password_hash: &str,
        color_index: i16,
    ) -> Result<UserRecord, ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .upsert_local_admin(email, display_name, password_hash, color_index)
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .upsert_local_admin(email, display_name, password_hash, color_index)
                    .await
            }
        }
    }

    pub async fn get_user_by_id(&self, user_id: Uuid) -> Result<Option<UserRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_user_by_id(user_id).await,
            Self::Sqlite(store) => store.get_user_by_id(user_id).await,
        }
    }

    pub async fn get_user_with_password_by_email(
        &self,
        email: &str,
    ) -> Result<Option<(UserRecord, Option<String>)>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_user_with_password_by_email(email).await,
            Self::Sqlite(store) => store.get_user_with_password_by_email(email).await,
        }
    }

    pub async fn search_users(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<UserRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.search_users(query, limit).await,
            Self::Sqlite(store) => store.search_users(query, limit).await,
        }
    }

    pub async fn create_session(
        &self,
        token_hash: &[u8],
        user_id: Uuid,
        ip_addr: Option<&str>,
        user_agent: Option<&str>,
        expires_at: OffsetDateTime,
    ) -> Result<(), ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .create_session(token_hash, user_id, ip_addr, user_agent, expires_at)
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .create_session(token_hash, user_id, ip_addr, user_agent, expires_at)
                    .await
            }
        }
    }

    pub async fn get_session_user(
        &self,
        token_hash: &[u8],
        sliding_ttl_days: u64,
    ) -> Result<Option<SessionUserRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_session_user(token_hash, sliding_ttl_days).await,
            Self::Sqlite(store) => store.get_session_user(token_hash, sliding_ttl_days).await,
        }
    }

    pub async fn lookup_active_session(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<(UserRecord, OffsetDateTime)>, ServerError> {
        match self {
            Self::Postgres(store) => store.lookup_active_session(token_hash).await,
            Self::Sqlite(store) => store.lookup_active_session(token_hash).await,
        }
    }

    pub async fn revoke_session(&self, token_hash: &[u8]) -> Result<bool, ServerError> {
        match self {
            Self::Postgres(store) => store.revoke_session(token_hash).await,
            Self::Sqlite(store) => store.revoke_session(token_hash).await,
        }
    }

    // ---- Documents ----

    pub async fn create_doc(&self, input: CreateDocInput) -> Result<DocRecord, ServerError> {
        self.create_doc_with_snapshot(input, build_initial_doc_snapshot(None, usize::MAX)?)
            .await
    }

    pub(crate) async fn create_doc_with_snapshot(
        &self,
        input: CreateDocInput,
        initial: InitialDocSnapshot,
    ) -> Result<DocRecord, ServerError> {
        self.create_doc_with_id(Uuid::now_v7(), input, initial)
            .await
    }

    pub(crate) async fn create_doc_with_id(
        &self,
        id: Uuid,
        input: CreateDocInput,
        initial: InitialDocSnapshot,
    ) -> Result<DocRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.create_doc_with_snapshot(id, input, initial).await,
            Self::Sqlite(store) => store.create_doc_with_snapshot(id, input, initial).await,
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
        self.update_doc_metadata(
            id,
            DocMetaChanges {
                title,
                tags,
                ..DocMetaChanges::default()
            },
        )
        .await
        .map(|(doc, _)| doc)
    }
    pub(crate) async fn update_doc_metadata(
        &self,
        id: Uuid,
        changes: DocMetaChanges,
    ) -> Result<(DocRecord, Option<bool>), ServerError> {
        match self {
            Self::Postgres(store) => store.update_doc_meta(id, changes).await,
            Self::Sqlite(store) => store.update_doc_meta(id, changes).await,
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

    // ---- Doc Members & Share Links ----

    pub async fn get_doc_member_role(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Role>, ServerError> {
        match self {
            Self::Postgres(store) => store.get_doc_member_role(doc_id, user_id).await,
            Self::Sqlite(store) => store.get_doc_member_role(doc_id, user_id).await,
        }
    }

    pub async fn list_doc_members(
        &self,
        doc_id: Uuid,
    ) -> Result<Vec<DocMemberRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.list_doc_members(doc_id).await,
            Self::Sqlite(store) => store.list_doc_members(doc_id).await,
        }
    }

    pub async fn upsert_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
        role: Role,
        added_by: Uuid,
    ) -> Result<DocMemberRecord, ServerError> {
        self.write_doc_member(doc_id, user_id, role, added_by, false)
            .await
            .map(|(member, _)| member)
    }

    pub(crate) async fn write_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
        role: Role,
        added_by: Uuid,
        if_missing: bool,
    ) -> Result<(DocMemberRecord, bool), ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .upsert_doc_member(doc_id, user_id, role, added_by, if_missing)
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .upsert_doc_member(doc_id, user_id, role, added_by, if_missing)
                    .await
            }
        }
    }

    pub async fn update_doc_member_role(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
        role: Role,
    ) -> Result<DocMemberRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.update_doc_member_role(doc_id, user_id, role).await,
            Self::Sqlite(store) => store.update_doc_member_role(doc_id, user_id, role).await,
        }
    }

    pub async fn remove_doc_member(
        &self,
        doc_id: Uuid,
        user_id: Uuid,
    ) -> Result<bool, ServerError> {
        match self {
            Self::Postgres(store) => store.remove_doc_member(doc_id, user_id).await,
            Self::Sqlite(store) => store.remove_doc_member(doc_id, user_id).await,
        }
    }

    pub async fn create_share_link(
        &self,
        input: CreateShareLinkInput,
    ) -> Result<ShareLinkRecord, ServerError> {
        match self {
            Self::Postgres(store) => store.create_share_link(input).await,
            Self::Sqlite(store) => store.create_share_link(input).await,
        }
    }

    pub async fn list_share_links(
        &self,
        doc_id: Uuid,
    ) -> Result<Vec<ShareLinkRecord>, ServerError> {
        match self {
            Self::Postgres(store) => store.list_share_links(doc_id).await,
            Self::Sqlite(store) => store.list_share_links(doc_id).await,
        }
    }

    pub async fn lookup_share_link_by_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<ShareLinkLookup>, ServerError> {
        match self {
            Self::Postgres(store) => store.lookup_share_link_by_hash(token_hash).await,
            Self::Sqlite(store) => store.lookup_share_link_by_hash(token_hash).await,
        }
    }

    pub async fn lookup_share_link_by_id(
        &self,
        link_id: Uuid,
    ) -> Result<Option<ShareLinkLookup>, ServerError> {
        match self {
            Self::Postgres(store) => store.lookup_share_link_by_id(link_id).await,
            Self::Sqlite(store) => store.lookup_share_link_by_id(link_id).await,
        }
    }

    pub async fn redeem_share_link_and_mint_grant(
        &self,
        link_id: Uuid,
        grant_token_hash: &[u8],
        anon_id: &str,
        default_ttl_days: u64,
    ) -> Result<Option<(ShareLinkLookup, OffsetDateTime)>, ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .redeem_share_link_and_mint_grant(
                        link_id,
                        grant_token_hash,
                        anon_id,
                        default_ttl_days,
                    )
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .redeem_share_link_and_mint_grant(
                        link_id,
                        grant_token_hash,
                        anon_id,
                        default_ttl_days,
                    )
                    .await
            }
        }
    }

    pub async fn revoke_share_link(
        &self,
        doc_id: Uuid,
        link_id: Uuid,
    ) -> Result<bool, ServerError> {
        match self {
            Self::Postgres(store) => store.revoke_share_link(doc_id, link_id).await,
            Self::Sqlite(store) => store.revoke_share_link(doc_id, link_id).await,
        }
    }

    pub async fn lookup_share_link_grant_by_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<ShareLinkGrantLookup>, ServerError> {
        match self {
            Self::Postgres(store) => store.lookup_share_link_grant_by_hash(token_hash).await,
            Self::Sqlite(store) => store.lookup_share_link_grant_by_hash(token_hash).await,
        }
    }

    /// Evaluates a live WebSocket peer's current effective role (`MAX(member_role, valid_grant_role)`)
    /// from the database, verifying any live session token and OIDC `require_login` constraint.
    /// Returns `Ok(None)` if the doc is missing/trashed, an attached session was revoked/expired,
    /// or all access was revoked/expired.
    pub async fn evaluate_peer_role(
        &self,
        doc_id: Uuid,
        user_id: Option<Uuid>,
        session_token_hash: Option<&[u8]>,
        grant_token_hash: Option<&[u8]>,
    ) -> Result<Option<PeerRoleEvaluation>, ServerError> {
        let Some(doc) = self.get_doc_by_id(doc_id).await? else {
            return Ok(None);
        };
        if doc.trashed_at.is_some() {
            return Ok(None);
        }

        let (live_user, session_expires_at) = if let Some(shash) = session_token_hash {
            let Some((user, expires_at)) = self.lookup_active_session(shash).await? else {
                return Ok(None);
            };
            if user_id != Some(user.id) {
                return Ok(None);
            }
            (Some(user), Some(expires_at))
        } else if user_id.is_some() {
            return Ok(None);
        } else {
            (None, None)
        };

        let member_role = if let Some(ref user) = live_user {
            if doc.owner_id == user.id {
                Some(Role::Owner)
            } else {
                self.get_doc_member_role(doc_id, user.id).await?
            }
        } else {
            None
        };

        let now = OffsetDateTime::now_utc();
        let has_oidc_session = live_user.as_ref().is_some_and(UserRecord::is_oidc_user);
        let link_info = if let Some(grant_hash) = grant_token_hash {
            match self.lookup_share_link_grant_by_hash(grant_hash).await? {
                Some(grant)
                    if grant.doc_id == doc_id
                        && !grant.doc_trashed
                        && grant.revoked_at.is_none()
                        && grant.link_expires_at.is_none_or(|exp| now < exp)
                        && grant.grant_expires_at.is_none_or(|exp| now < exp)
                        && (!grant.require_login || has_oidc_session) =>
                {
                    let eff_exp = min_opt_time(grant.link_expires_at, grant.grant_expires_at);
                    Some((grant.role, eff_exp))
                }
                _ => None,
            }
        } else {
            None
        };

        match (member_role, link_info) {
            (Some(m), Some((l_role, l_exp))) => {
                let effective = m.max(l_role);
                let relies_on_link = l_role > m;
                Ok(Some(PeerRoleEvaluation {
                    role: effective,
                    session_expires_at,
                    link_expires_at: if relies_on_link { l_exp } else { None },
                }))
            }
            (Some(m), None) => Ok(Some(PeerRoleEvaluation {
                role: m,
                session_expires_at,
                link_expires_at: None,
            })),
            (None, Some((l_role, l_exp))) => Ok(Some(PeerRoleEvaluation {
                role: l_role,
                session_expires_at,
                link_expires_at: l_exp,
            })),
            (None, None) => Ok(None),
        }
    }

    // ---- Audit Logs ----

    pub async fn insert_audit_log(&self, entry: NewAuditLog) -> Result<i64, ServerError> {
        match self {
            Self::Postgres(store) => store.insert_audit_log(entry).await,
            Self::Sqlite(store) => store.insert_audit_log(entry).await,
        }
    }

    pub async fn list_audit_logs(
        &self,
        query: &AuditLogQuery,
    ) -> Result<AuditLogPage, ServerError> {
        match self {
            Self::Postgres(store) => store.list_audit_logs(query).await,
            Self::Sqlite(store) => store.list_audit_logs(query).await,
        }
    }

    // ---- CRDT Room State ----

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

pub fn role_to_db_str(role: Role) -> &'static str {
    match role {
        Role::View => "view",
        Role::Comment => "comment",
        Role::Suggest => "suggest",
        Role::Edit => "edit",
        Role::Owner => "owner",
    }
}

pub fn parse_db_role(raw: &str) -> Result<Role, ServerError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "view" => Ok(Role::View),
        "comment" => Ok(Role::Comment),
        "suggest" => Ok(Role::Suggest),
        "edit" => Ok(Role::Edit),
        "owner" => Ok(Role::Owner),
        other => Err(ServerError::InvalidInput {
            code: "INVALID_ROLE",
            message: format!(
                "unsupported role '{other}'; expected view, comment, suggest, edit, or owner"
            ),
        }),
    }
}

pub fn parse_share_link_role(raw: &str) -> Result<Role, ServerError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "view" => Ok(Role::View),
        "comment" => Ok(Role::Comment),
        "suggest" => Ok(Role::Suggest),
        "edit" => Ok(Role::Edit),
        other => Err(ServerError::InvalidInput {
            code: "INVALID_ROLE",
            message: format!(
                "unsupported share link role '{other}'; expected view, comment, suggest, or edit"
            ),
        }),
    }
}

pub fn parse_rfc3339_utc(raw: &str) -> Result<OffsetDateTime, ServerError> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339)
        .map(|dt| dt.to_offset(UtcOffset::UTC))
        .map_err(|err| ServerError::InvalidInput {
            code: "INVALID_TIMESTAMP",
            message: format!("invalid RFC 3339 timestamp '{raw}': {err}"),
        })
}

pub(crate) struct InitialDocSnapshot {
    pub warnings: Vec<String>,
    pub version_vector: Vec<u8>,
    pub frontiers: Vec<u8>,
    pub snapshot_blob: Vec<u8>,
    pub content_md: String,
}

pub(crate) fn build_initial_doc_snapshot(
    markdown: Option<(&str, paraph_core::VerifiedActor)>,
    max_bytes: usize,
) -> Result<InitialDocSnapshot, ServerError> {
    let doc = LoroDoc::new();
    init_empty_doc(&doc)?;
    let mut warnings = Vec::new();
    if let Some((text, actor)) = markdown {
        warnings = paraph_core::apply_raw_markdown_edit(
            &doc,
            text,
            paraph_core::WriteMode::DirectEdit,
            &actor,
        )?
        .warnings;
    }
    let snapshot_blob = doc
        .export(ExportMode::Snapshot)
        .map_err(paraph_core::CoreError::from)?;
    if snapshot_blob.len() > max_bytes {
        return Err(ServerError::InvalidInput {
            code: "DOCUMENT_TOO_LARGE",
            message: "document exceeds configured size limit".into(),
        });
    }
    let version_vector = doc.oplog_vv().encode();
    let frontiers = doc.oplog_frontiers().encode();
    let content_md = project_markdown(&doc, MarkdownExportMode::AcceptedBaseline)?.markdown;
    Ok(InitialDocSnapshot {
        warnings,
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

pub(crate) fn clamp_audit_limit(limit: u32) -> i64 {
    i64::from(limit.clamp(1, MAX_AUDIT_LIMIT))
}

pub(crate) fn clamp_user_search_limit(limit: u32) -> i64 {
    i64::from(limit.clamp(1, MAX_USER_SEARCH_LIMIT))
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

        let many_tokens = (0..30)
            .map(|i| format!("tok{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let pg_expr = build_postgres_fts_query(&many_tokens).unwrap();
        assert_eq!(pg_expr.split(" & ").count(), MAX_SEARCH_TOKENS);
        let sq_expr = build_sqlite_fts_query(&many_tokens).unwrap();
        assert_eq!(sq_expr.split_whitespace().count(), MAX_SEARCH_TOKENS);

        let long_query = format!("{} tailtoken", "a".repeat(300));
        let pg_long = build_postgres_fts_query(&long_query).unwrap();
        assert!(!pg_long.contains("tailtoken"));
        assert_eq!(pg_long.len(), MAX_SEARCH_QUERY_CHARS + 4);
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
