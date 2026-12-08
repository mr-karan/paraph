use super::{DbStore, DocRecord, ServerError, Uuid};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use std::collections::BTreeSet;
use time::OffsetDateTime;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Mention,
    CommentReply,
    ReviewRequested,
    DocApproved,
    AgentSuggestion,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::CommentReply => "comment_reply",
            Self::ReviewRequested => "review_requested",
            Self::DocApproved => "doc_approved",
            Self::AgentSuggestion => "agent_suggestion",
        }
    }
    fn target(self) -> &'static str {
        match self {
            Self::Mention | Self::CommentReply => "comment",
            Self::ReviewRequested | Self::DocApproved => "review",
            Self::AgentSuggestion => "suggestion",
        }
    }
}

#[derive(Clone, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Notification {
    pub id: String,
    pub kind: String,
    pub doc_id: Option<String>,
    pub doc_slug: String,
    pub doc_title: String,
    pub actor_name: String,
    pub actor_token_id: Option<String>,
    pub target_type: String,
    pub target_id: String,
    pub excerpt: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub read_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
pub(crate) struct Notice<'a> {
    pub doc: &'a DocRecord,
    pub actor: Option<Uuid>,
    pub actor_name: &'a str,
    pub actor_token_id: Option<Uuid>,
    pub kind: Kind,
    pub target: String,
    pub excerpt: &'a str,
}
#[derive(FromRow)]
pub(crate) struct Recipient {
    #[sqlx(rename = "recipient_id")]
    pub user: sqlx::types::Text<Uuid>,
    pub email: String,
    #[sqlx(flatten)]
    pub notification: Notification,
    pub unread: i64,
}
pub(super) fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "notification delivery",
        source,
    }
}
macro_rules! fields {
    () => {
        "CAST(id AS TEXT) id,kind,CAST(doc_id AS TEXT) doc_id,doc_slug,doc_title,actor_name,CAST(actor_token_id AS TEXT) AS actor_token_id,target_type,target_id,excerpt,read_at,created_at"
    };
}
impl DbStore {
    pub(crate) async fn notify(
        &self,
        n: &Notice<'_>,
        users: BTreeSet<Uuid>,
    ) -> Result<Vec<Recipient>, ServerError> {
        let recipients: Vec<_> = users
            .into_iter()
            .filter(|user| Some(*user) != n.actor || n.actor_token_id.is_some())
            .map(|user| (user, Uuid::now_v7()))
            .collect();
        if recipients.is_empty() {
            return Ok(Vec::new());
        }
        let candidates = match self {
            Self::Postgres(_) => "SELECT CAST(pair->>0 AS UUID) AS recipient, CAST(pair->>1 AS UUID) AS notice FROM jsonb_array_elements($1) AS pair",
            Self::Sqlite(_) => "SELECT value->>0 AS recipient, value->>1 AS notice FROM json_each($1)",
        };
        let insert=format!("WITH candidates AS ({candidates})
            INSERT INTO notifications (id,user_id,kind,doc_id,doc_slug,doc_title,actor_user_id,actor_name,target_type,target_id,excerpt,created_at,actor_token_id)
            SELECT notice,recipient,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12 FROM candidates
            WHERE recipient=$13 OR EXISTS(SELECT 1 FROM effective_doc_members WHERE doc_id=$3 AND user_id=recipient)");
        let select=format!("SELECT CAST(n.id AS TEXT) id, CAST(n.user_id AS TEXT) AS recipient_id, u.email, n.kind,
            CAST(n.doc_id AS TEXT) doc_id,n.doc_slug,n.doc_title,n.actor_name,CAST(n.actor_token_id AS TEXT) AS actor_token_id,n.target_type,n.target_id,n.excerpt,n.read_at,n.created_at,
            (SELECT COUNT(*) FROM notifications counts WHERE counts.user_id=n.user_id AND counts.read_at IS NULL) AS unread
            FROM notifications n JOIN users u ON u.id=n.user_id WHERE n.id IN (SELECT notice FROM ({candidates}) candidate_ids)");
        let excerpt: String = n.excerpt.chars().take(240).collect();
        database!(self, write_pool, |pool, id, now| {
            let mut tx = pool.begin().await.map_err(db_error)?;
            sqlx::query(&insert)
                .bind(sqlx::types::Json(&recipients))
                .bind(n.kind.name())
                .bind(id(n.doc.id))
                .bind(&n.doc.slug)
                .bind(&n.doc.title)
                .bind(n.actor.map(id))
                .bind(n.actor_name)
                .bind(n.kind.target())
                .bind(&n.target)
                .bind(excerpt)
                .bind(now())
                .bind(n.actor_token_id.map(id))
                .bind(id(n.doc.owner_id))
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            let result = sqlx::query_as(&select)
                .bind(sqlx::types::Json(&recipients))
                .fetch_all(&mut *tx)
                .await
                .map_err(db_error)?;
            tx.commit().await.map_err(db_error)?;
            Ok(result)
        })
    }
    pub(crate) async fn suggestion_recipients(
        &self,
        doc: &DocRecord,
    ) -> Result<BTreeSet<Uuid>, ServerError> {
        let rows: Vec<sqlx::types::Text<Uuid>> = database!(self, read_pool, |pool, id, _now| {
            sqlx::query_scalar("SELECT CAST(user_id AS TEXT) FROM (SELECT user_id FROM doc_members WHERE doc_id=$1 AND role='edit' UNION SELECT reviewer_id FROM doc_approvals WHERE doc_id=$1) candidates WHERE user_id<>$2 ORDER BY 1 LIMIT 49")
              .bind(id(doc.id)).bind(id(doc.owner_id)).fetch_all(pool).await.map_err(db_error)?
        });
        Ok(rows
            .into_iter()
            .map(|v| v.0)
            .chain([doc.owner_id])
            .collect())
    }
    pub(crate) async fn unread(&self, user: Uuid) -> Result<i64, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM notifications WHERE user_id=$1 AND read_at IS NULL",
            )
            .bind(id(user))
            .fetch_one(pool)
            .await
            .map_err(db_error)
        })
    }
    pub(crate) async fn inbox(
        &self,
        user: Uuid,
        unread: bool,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Notification>, i64, i64), ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            let counts: (i64, i64) = sqlx::query_as(
                "SELECT COUNT(*),COUNT(*)-COUNT(read_at) FROM notifications WHERE user_id=$1",
            )
            .bind(id(user))
            .fetch_one(pool)
            .await
            .map_err(db_error)?;
            let items=sqlx::query_as(concat!("SELECT ",fields!()," FROM notifications WHERE user_id=$1 AND (NOT $2 OR read_at IS NULL) ORDER BY created_at DESC,id DESC LIMIT $3 OFFSET $4"))
                .bind(id(user))
                .bind(unread)
                .bind(limit)
                .bind(offset)
                .fetch_all(pool)
                .await
                .map_err(db_error)?;
            Ok((items, if unread { counts.1 } else { counts.0 }, counts.1))
        })
    }
    pub(crate) async fn read_notification(
        &self,
        user: Uuid,
        key: Uuid,
    ) -> Result<OffsetDateTime, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            sqlx::query_scalar("UPDATE notifications SET read_at=COALESCE(read_at,$1) WHERE user_id=$2 AND id=$3 RETURNING read_at")
                .bind(now())
                .bind(id(user))
                .bind(id(key))
                .fetch_optional(pool)
                .await
                .map_err(db_error)?
                .ok_or(ServerError::NotFound{code:"NOT_FOUND",message:"notification does not exist".into()})
        })
    }
    pub(crate) async fn read_all(&self, user: Uuid) -> Result<u64, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            Ok(sqlx::query(
                "UPDATE notifications SET read_at=$1 WHERE user_id=$2 AND read_at IS NULL",
            )
            .bind(now())
            .bind(id(user))
            .execute(pool)
            .await
            .map_err(db_error)?
            .rows_affected())
        })
    }
}
