use std::collections::{BTreeSet, HashSet};
use std::pin::Pin;

use argon2::password_hash::Encoding;
use loro::cursor::Cursor;
use loro::{ContainerID, ContainerType};
use serde::Serialize;
use sqlx::types::{Json, Text};
use time::OffsetDateTime;
use tokio_stream::{Stream, StreamExt};
use uuid::Uuid;

use super::{DbStore, NewAuditLog};
use crate::error::ServerError;

const MAX_CURSOR_BYTES: usize = 512;
const MAX_CURSOR_BASE64: usize = MAX_CURSOR_BYTES.div_ceil(3) * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentStatus {
    Open,
    Resolved,
}

impl CommentStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
        }
    }

    pub(crate) fn parse(status: &str) -> Result<Self, ServerError> {
        match status {
            "open" => Ok(Self::Open),
            "resolved" => Ok(Self::Resolved),
            _ => Err(ServerError::InvalidInput {
                code: "INVALID_STATUS",
                message: "expected open, resolved, or all".into(),
            }),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentThread {
    pub id: Uuid,
    pub doc_id: Uuid,
    pub suggestion_id: Option<String>,
    pub start_cursor: Option<String>,
    pub end_cursor: Option<String>,
    pub start_container_id: Option<String>,
    pub end_container_id: Option<String>,
    pub quoted_text: String,
    pub anchor_orphaned: bool,
    pub status: CommentStatus,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_link_id: Option<Uuid>,
    pub created_by_name: String,
    pub resolved_by_user_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub resolved_at: Option<OffsetDateTime>,
    pub messages: Vec<CommentMessage>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MentionTarget {
    #[serde(serialize_with = "serialize_user_id")]
    pub user_id: Text<Uuid>,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: i16,
    pub is_collaborator: bool,
}

fn serialize_user_id<S: serde::Serializer>(
    id: &Text<Uuid>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    id.0.serialize(serializer)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentMessage {
    pub author_token_id: Option<Uuid>,
    pub id: Uuid,
    pub author_user_id: Option<Uuid>,
    pub author_anon_id: Option<String>,
    pub author_name: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: Option<i16>,
    pub body_md: String,
    pub mentions: Vec<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub edited_at: Option<OffsetDateTime>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentList {
    pub comments: Vec<CommentThread>,
    pub open_count: usize,
    pub resolved_count: usize,
}

#[derive(Serialize)]
pub struct CommentData {
    pub comment: CommentThread,
}

pub struct CommentActor<'a> {
    pub token_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub link_id: Option<Uuid>,
    pub anon_id: Option<&'a str>,
    pub display_name: &'a str,
    pub can_moderate: bool,
}

pub struct CommentBody {
    pub(super) markdown: String,
    pub(super) mention_ids: Vec<Uuid>,
    pub(super) team_ids: Vec<Uuid>,
}

/// A mention after its opening `@[`, followed by the rest of the comment text.
struct Mention<'a> {
    label: &'a str,
    kind: &'a str,
    id: Uuid,
    rest: &'a str,
}

impl<'a> Mention<'a> {
    fn parse(text: &'a str) -> Option<Self> {
        let (label, target) = text.split_once("](")?;
        if label.is_empty() || label.contains([']', '\n', '\r']) {
            return None;
        }
        let (destination, rest) = target.split_once(')')?;
        let (kind, raw_id) = destination.split_once(':')?;
        if !kind.eq_ignore_ascii_case("user") && !kind.eq_ignore_ascii_case("team") {
            return None;
        }
        let id = raw_id.parse::<Uuid>().ok()?;
        raw_id
            .eq_ignore_ascii_case(id.hyphenated().encode_lower(&mut Uuid::encode_buffer()))
            .then_some(Self {
                label,
                kind,
                id,
                rest,
            })
    }
}

pub(crate) fn comment_mention_labels(markdown: &str) -> String {
    let mut parts = markdown.split("@[");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        text.push('@');
        if let Some(mention) = Mention::parse(part) {
            text.push_str(mention.label);
            text.push_str(mention.rest);
        } else {
            text.push('[');
            text.push_str(part);
        }
    }
    text
}

impl CommentBody {
    pub fn parse(markdown: String) -> Result<Self, ServerError> {
        let markdown = markdown.trim();
        if markdown.is_empty() || markdown.len() > 16 * 1024 || markdown.contains('\0') {
            return Err(ServerError::InvalidInput {
                code: "INVALID_COMMENT_BODY",
                message: "bodyMd must contain text and fit within 16 KiB".into(),
            });
        }
        let parse_ids = |kind: &str| {
            let mut seen = HashSet::new();
            markdown
                .split("@[")
                .skip(1)
                .filter_map(Mention::parse)
                .filter(|mention| mention.kind == kind)
                .map(|mention| mention.id)
                .filter(|id| seen.insert(*id))
                .collect()
        };
        let mention_ids = parse_ids("user");
        let team_ids = parse_ids("team");
        Ok(Self {
            team_ids,
            markdown: markdown.to_owned(),
            mention_ids,
        })
    }
}

pub struct CommentAnchor {
    pub(super) cursor: Option<Vec<u8>>,
    pub(super) container_id: Option<String>,
}

impl CommentAnchor {
    pub fn parse(
        cursor: Option<String>,
        container_id: Option<String>,
    ) -> Result<Self, ServerError> {
        let invalid = || {
            ServerError::InvalidInput {
            code: "INVALID_COMMENT_CURSOR",
            message: "expected a base64 Loro text cursor of at most 512 bytes and its matching container ID".into(),
        }
        };
        let container_id = container_id
            .map(|id| {
                if id.len() > MAX_CURSOR_BYTES || id.contains('\0') {
                    return Err(invalid());
                }
                ContainerID::try_from(id.as_str())
                    .ok()
                    .filter(|id| id.container_type() == ContainerType::Text)
                    .map(|id| id.to_string())
                    .ok_or_else(invalid)
            })
            .transpose()?;
        let Some(encoded) = cursor else {
            return Ok(Self {
                cursor: None,
                container_id,
            });
        };
        if encoded.len() > MAX_CURSOR_BASE64 {
            return Err(invalid());
        }
        let unpadded = encoded.trim_end_matches('=');
        if encoded != unpadded && (encoded.len() % 4 != 0 || encoded.len() - unpadded.len() > 2) {
            return Err(invalid());
        }
        let mut buffer = [0; MAX_CURSOR_BYTES];
        let bytes = Encoding::B64
            .decode(unpadded, &mut buffer)
            .map_err(|_| invalid())?;
        let decoded = Cursor::decode(bytes).map_err(|_| invalid())?;
        // The cursor decoder can accept trailing bytes. Require a canonical encoding.
        if decoded.encode() != bytes || decoded.container.container_type() != ContainerType::Text {
            return Err(invalid());
        }
        let decoded_id = decoded.container.to_string();
        if decoded_id.contains('\0') || container_id.is_some_and(|id| id != decoded_id) {
            return Err(invalid());
        }
        Ok(Self {
            cursor: Some(bytes.to_vec()),
            container_id: Some(decoded_id),
        })
    }
}

pub struct NewComment {
    pub suggestion_id: Option<String>,
    pub start: CommentAnchor,
    pub end: CommentAnchor,
    pub quoted_text: String,
    pub body: CommentBody,
}

pub enum CommentMutation {
    Create(Box<NewComment>),
    Reply {
        comment_id: Uuid,
        body: CommentBody,
    },
    Edit {
        comment_id: Uuid,
        message_id: Uuid,
        body: CommentBody,
    },
    Delete {
        comment_id: Uuid,
        message_id: Uuid,
    },
    RefreshAnchor {
        comment_id: Uuid,
        update: CommentAnchorUpdate,
        audit: AnchorAuditContext,
    },
    SetStatus {
        comment_id: Uuid,
        status: CommentStatus,
    },
}

pub enum CommentAnchorUpdate {
    Orphaned,
    Restored {
        start: CommentAnchor,
        end: CommentAnchor,
    },
}

pub struct AnchorAuditContext {
    pub ip_addr: Option<String>,
    pub user_agent: Option<String>,
}

impl AnchorAuditContext {
    pub(super) fn entry(
        self,
        doc_id: Uuid,
        comment_id: Uuid,
        actor: &CommentActor<'_>,
    ) -> NewAuditLog {
        NewAuditLog {
            actor_token_id: actor.token_id,
            actor_user_id: actor.user_id,
            actor_link_id: actor.link_id,
            actor_anon_id: actor.anon_id.map(str::to_owned),
            ip_addr: self.ip_addr,
            user_agent: self.user_agent,
            doc_id: Some(doc_id),
            action: "comment.reanchor".into(),
            metadata: serde_json::json!({ "commentId": comment_id }),
        }
    }
}

pub struct CommentChange {
    pub comment: CommentThread,
    pub changed: bool,
}

impl DbStore {
    /// Read only the containers needed to preserve comment cursor identities during a suggestion.
    pub(crate) async fn markdown_comment_anchors(
        &self,
        doc_id: Uuid,
        mode: &paraph_core::WriteMode,
    ) -> Result<BTreeSet<String>, ServerError> {
        if matches!(mode, paraph_core::WriteMode::DirectEdit) {
            return Ok(BTreeSet::new());
        }
        const SQL: &str = "SELECT DISTINCT start_container_id, end_container_id FROM comments
                           WHERE doc_id = $1 AND NOT anchor_orphaned
                             AND (start_cursor IS NOT NULL OR end_cursor IS NOT NULL)";
        let rows: Vec<(Option<String>, Option<String>)> = match self {
            Self::Postgres(store) => {
                sqlx::query_as(SQL)
                    .bind(doc_id)
                    .fetch_all(&store.pool)
                    .await
            }
            Self::Sqlite(store) => {
                sqlx::query_as(SQL)
                    .bind(doc_id.to_string())
                    .fetch_all(&store.read_pool)
                    .await
            }
        }
        .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .flat_map(|(start, end)| [start, end])
            .flatten()
            .collect())
    }

    pub async fn list_comments(
        &self,
        doc_id: Uuid,
        status: Option<CommentStatus>,
    ) -> Result<CommentList, ServerError> {
        let mut stream = self.comment_rows(doc_id);
        let mut rows = Vec::new();
        while let Some(row) = stream.next().await {
            rows.push(row.map_err(db_error)?);
        }
        let mut list = CommentList::default();
        for comment in group_threads(rows)? {
            match comment.status {
                CommentStatus::Open => list.open_count += 1,
                CommentStatus::Resolved => list.resolved_count += 1,
            }
            if status.is_none_or(|status| status == comment.status) {
                list.comments.push(comment);
            }
        }
        Ok(list)
    }

    fn comment_rows(&self, doc_id: Uuid) -> CommentRows<'_> {
        match self {
            Self::Postgres(store) => store.comment_rows(doc_id),
            Self::Sqlite(store) => store.comment_rows(doc_id),
        }
    }

    pub(crate) async fn export_comment_threads(
        &self,
        doc_id: Uuid,
        mut remaining: usize,
    ) -> Result<Option<Vec<CommentThread>>, ServerError> {
        let mut stream = self.comment_rows(doc_id);
        let mut rows = Vec::new();
        while let Some(row) = stream.next().await {
            let row = row.map_err(db_error)?;
            let Some(bytes_left) = remaining.checked_sub(row.memory_bytes()) else {
                return Ok(None);
            };
            remaining = bytes_left;
            rows.push(row);
        }
        group_threads(rows).map(Some)
    }

    pub async fn mutate_comment(
        &self,
        doc_id: Uuid,
        actor: &CommentActor<'_>,
        mutation: CommentMutation,
    ) -> Result<CommentChange, ServerError> {
        match self {
            Self::Postgres(store) => store.mutate_comment(doc_id, actor, mutation).await,
            Self::Sqlite(store) => store.mutate_comment(doc_id, actor, mutation).await,
        }
    }

    pub async fn mention_targets(
        &self,
        doc_id: Uuid,
        query: &str,
        include_workspace: bool,
    ) -> Result<Vec<MentionTarget>, ServerError> {
        match self {
            Self::Postgres(store) => {
                store
                    .mention_targets(doc_id, query, include_workspace)
                    .await
            }
            Self::Sqlite(store) => {
                store
                    .mention_targets(doc_id, query, include_workspace)
                    .await
            }
        }
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct AnchorCursorRow {
    pub(super) id: String,
    pub(super) start_cursor: Option<Vec<u8>>,
    pub(super) end_cursor: Option<Vec<u8>>,
}

impl AnchorCursorRow {
    pub(super) fn refresh(&self, doc: &loro::LoroDoc) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        let refresh = |bytes: &[u8]| {
            let cursor = Cursor::decode(bytes).ok()?;
            doc.get_cursor_pos(&cursor)
                .ok()?
                .update
                .map(|cursor| cursor.encode())
        };
        (
            self.start_cursor.as_deref().and_then(refresh),
            self.end_cursor.as_deref().and_then(refresh),
        )
    }
}

pub(super) type CommentRows<'a> =
    Pin<Box<dyn Stream<Item = Result<CommentRow, sqlx::Error>> + Send + 'a>>;

#[derive(sqlx::FromRow)]
pub(super) struct CommentRow {
    id: Text<Uuid>,
    doc_id: Text<Uuid>,
    suggestion_id: Option<String>,
    start_cursor: Option<Vec<u8>>,
    end_cursor: Option<Vec<u8>>,
    start_container_id: Option<String>,
    end_container_id: Option<String>,
    quoted_text: String,
    anchor_orphaned: bool,
    status: String,
    created_by_user_id: Option<Text<Uuid>>,
    created_by_link_id: Option<Text<Uuid>>,
    created_by_name: String,
    resolved_by_user_id: Option<Text<Uuid>>,
    created_at: OffsetDateTime,
    resolved_at: Option<OffsetDateTime>,
    message_id: Text<Uuid>,
    author_token_id: Option<Text<Uuid>>,
    author_user_id: Option<Text<Uuid>>,
    author_anon_id: Option<String>,
    author_name: String,
    display_name: String,
    avatar_url: Option<String>,
    color_index: Option<i16>,
    body_md: String,
    mentions: Json<Vec<Uuid>>,
    message_created_at: OffsetDateTime,
    edited_at: Option<OffsetDateTime>,
}

impl CommentRow {
    fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.quoted_text.capacity()
            + self.status.capacity()
            + self.created_by_name.capacity()
            + self.author_name.capacity()
            + self.display_name.capacity()
            + self.body_md.capacity()
            + self.mentions.0.capacity() * std::mem::size_of::<Uuid>()
            + self.start_cursor.as_ref().map_or(0, Vec::capacity)
            + self.end_cursor.as_ref().map_or(0, Vec::capacity)
            + self.suggestion_id.as_ref().map_or(0, String::capacity)
            + self.start_container_id.as_ref().map_or(0, String::capacity)
            + self.end_container_id.as_ref().map_or(0, String::capacity)
            + self.author_anon_id.as_ref().map_or(0, String::capacity)
            + self.avatar_url.as_ref().map_or(0, String::capacity)
    }
}

fn encode_cursor(bytes: Vec<u8>) -> Result<String, ServerError> {
    let mut buffer = vec![0; Encoding::B64.encoded_len(&bytes)];
    let encoded = Encoding::B64
        .encode(&bytes, &mut buffer)
        .map_err(|err| db_error(sqlx::Error::Decode(Box::new(err))))?;
    let mut encoded = encoded.to_owned();
    while encoded.len() % 4 != 0 {
        encoded.push('=');
    }
    Ok(encoded)
}

pub(super) fn group_threads(rows: Vec<CommentRow>) -> Result<Vec<CommentThread>, ServerError> {
    let mut threads: Vec<CommentThread> = Vec::new();
    for row in rows {
        let message = CommentMessage {
            id: row.message_id.0,
            author_token_id: row.author_token_id.map(Text::into_inner),
            author_user_id: row.author_user_id.map(Text::into_inner),
            author_anon_id: row.author_anon_id,
            author_name: row.author_name,
            display_name: row.display_name,
            avatar_url: row.avatar_url,
            color_index: match (row.author_user_id, row.author_token_id) {
                (Some(owner), Some(token)) => Some(crate::auth::token_color_index(
                    &crate::auth::token_actor_key(owner.0, token.0),
                )),
                _ => row.color_index,
            },
            body_md: row.body_md,
            mentions: row.mentions.0,
            created_at: row.message_created_at,
            edited_at: row.edited_at,
        };
        if let Some(thread) = threads.last_mut().filter(|thread| thread.id == row.id.0) {
            thread.messages.push(message);
            continue;
        }
        threads.push(CommentThread {
            id: row.id.0,
            doc_id: row.doc_id.0,
            suggestion_id: row.suggestion_id,
            start_cursor: row.start_cursor.map(encode_cursor).transpose()?,
            end_cursor: row.end_cursor.map(encode_cursor).transpose()?,
            start_container_id: row.start_container_id,
            end_container_id: row.end_container_id,
            quoted_text: row.quoted_text,
            anchor_orphaned: row.anchor_orphaned,
            status: CommentStatus::parse(&row.status)?,
            created_by_user_id: row.created_by_user_id.map(Text::into_inner),
            created_by_link_id: row.created_by_link_id.map(Text::into_inner),
            created_by_name: row.created_by_name,
            resolved_by_user_id: row.resolved_by_user_id.map(Text::into_inner),
            created_at: row.created_at,
            resolved_at: row.resolved_at,
            messages: vec![message],
        });
    }
    Ok(threads)
}

#[derive(sqlx::FromRow)]
pub(super) struct MessageOwnership {
    author_user_id: Option<Text<Uuid>>,
    pub(super) author_anon_id: Option<String>,
    is_root: bool,
}

impl MessageOwnership {
    pub(super) fn authorize(
        &self,
        actor: &CommentActor<'_>,
        delete: bool,
    ) -> Result<(), ServerError> {
        let is_author = match actor.user_id {
            Some(id) => self.author_user_id == Some(Text(id)),
            None => actor.anon_id.is_some() && self.author_anon_id.as_deref() == actor.anon_id,
        };
        if !is_author && !actor.can_moderate {
            return Err(ServerError::Forbidden {
                code: "FORBIDDEN",
                message: "only the message author, document owner, or instance admin may change this message".into(),
            });
        }
        if delete && self.is_root {
            return Err(ServerError::InvalidInput {
                code: "CANNOT_DELETE_ROOT_MESSAGE",
                message: "the first message in a comment thread cannot be deleted".into(),
            });
        }
        Ok(())
    }
}

pub(super) fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "comments",
        source,
    }
}

pub(super) fn missing_comment() -> ServerError {
    ServerError::NotFound {
        code: "COMMENT_NOT_FOUND",
        message: "comment thread was not found".into(),
    }
}

pub(super) fn missing_message() -> ServerError {
    ServerError::NotFound {
        code: "COMMENT_MESSAGE_NOT_FOUND",
        message: "comment message was not found".into(),
    }
}

pub(super) fn retain_mentions(ids: Vec<Uuid>, found: Vec<Text<Uuid>>) -> Vec<Uuid> {
    let found: HashSet<_> = found.into_iter().map(Text::into_inner).collect();
    ids.into_iter().filter(|id| found.contains(id)).collect()
}
