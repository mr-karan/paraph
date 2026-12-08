use sqlx::types::Json;
use sqlx::SqliteConnection;
use uuid::Uuid;

use super::SqliteStore;
use crate::error::ServerError;
use crate::store::comments::{
    db_error, group_threads, missing_comment, missing_message, retain_mentions, AnchorCursorRow,
    CommentActor, CommentAnchorUpdate, CommentBody, CommentChange, CommentMutation, CommentRows,
    CommentStatus, MentionTarget, MessageOwnership,
};
use crate::store::MAX_USER_SEARCH_LIMIT;

const SELECT_COMMENTS: &str = "
    SELECT CAST(c.id AS TEXT) AS id, CAST(c.doc_id AS TEXT) AS doc_id,
           c.suggestion_id, c.start_cursor, c.end_cursor, c.start_container_id, c.end_container_id,
           c.quoted_text, c.anchor_orphaned, c.status, c.created_by_name,
           CAST(c.created_by_user_id AS TEXT) AS created_by_user_id,
           CAST(c.created_by_link_id AS TEXT) AS created_by_link_id,
           CAST(c.resolved_by_user_id AS TEXT) AS resolved_by_user_id, c.created_at, c.resolved_at,
           CAST(m.id AS TEXT) AS message_id, CAST(m.author_user_id AS TEXT) AS author_user_id,
           CAST(m.author_token_id AS TEXT) AS author_token_id, m.author_anon_id, m.author_name,
           COALESCE(u.display_name, m.author_name) AS display_name,
           u.avatar_url, u.color_index, m.body_md, m.mentions AS mentions,
           m.created_at AS message_created_at, m.edited_at
    FROM comments c
    JOIN comment_messages m ON m.comment_id = c.id
    LEFT JOIN users u ON u.id = m.author_user_id AND m.author_token_id IS NULL
    WHERE c.doc_id = $1 AND ($2 IS NULL OR c.id = $2)
    ORDER BY c.created_at, c.id, m.created_at, m.id";

impl SqliteStore {
    pub(super) async fn refresh_open_cursors(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        doc_id: Uuid,
        doc: &loro::LoroDoc,
    ) -> Result<(), ServerError> {
        let anchors = sqlx::query_as::<_, AnchorCursorRow>(
            "SELECT CAST(id AS TEXT) AS id, start_cursor, end_cursor FROM comments
             WHERE doc_id = ?1 AND status = 'open' AND NOT anchor_orphaned
               AND (start_cursor IS NOT NULL OR end_cursor IS NOT NULL)",
        )
        .bind(doc_id.to_string())
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
        for row in anchors {
            let (start, end) = row.refresh(doc);
            if start.is_some() || end.is_some() {
                sqlx::query(
                    "UPDATE comments SET start_cursor = COALESCE(?1, start_cursor),
                                         end_cursor = COALESCE(?2, end_cursor)
                     WHERE id = ?3",
                )
                .bind(start)
                .bind(end)
                .bind(row.id)
                .execute(&mut **tx)
                .await
                .map_err(db_error)?;
            }
        }
        Ok(())
    }

    pub(in crate::store) fn comment_rows(&self, doc_id: Uuid) -> CommentRows<'_> {
        sqlx::query_as(SELECT_COMMENTS)
            .bind(doc_id.to_string())
            .bind(None::<&str>)
            .fetch(&self.read_pool)
    }

    pub(in crate::store) async fn mutate_comment(
        &self,
        doc_id: Uuid,
        actor: &CommentActor<'_>,
        mutation: CommentMutation,
    ) -> Result<CommentChange, ServerError> {
        let mut tx = self
            .write_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        // Hold the write lock until the thread, count, and response snapshot are consistent.
        let active =
            sqlx::query_scalar::<_, i32>("SELECT 1 FROM docs WHERE id = $1 AND trashed_at IS NULL")
                .bind(doc_id.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
        if active.is_none() {
            let exists = sqlx::query_scalar::<_, i32>("SELECT 1 FROM docs WHERE id = $1")
                .bind(doc_id.to_string())
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
            return Err(if exists.is_some() {
                ServerError::DocTrashed(doc_id.to_string())
            } else {
                ServerError::DocNotFound(doc_id.to_string())
            });
        }

        let mut changed = true;
        let mut count_delta = 0;
        let comment_id = match mutation {
            CommentMutation::Create(input) => {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO comments
                     (id, doc_id, suggestion_id, start_cursor, end_cursor, start_container_id,
                      end_container_id, quoted_text, created_by_user_id, created_by_link_id,
                      created_by_name, created_at)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                )
                .bind(id.to_string())
                .bind(doc_id.to_string())
                .bind(input.suggestion_id)
                .bind(input.start.cursor)
                .bind(input.end.cursor)
                .bind(input.start.container_id)
                .bind(input.end.container_id)
                .bind(input.quoted_text)
                .bind(actor.user_id.map(|id| id.to_string()))
                .bind(actor.link_id.map(|id| id.to_string()))
                .bind(actor.display_name)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
                insert_message(&mut tx, doc_id, id, actor, input.body).await?;
                count_delta = 1;
                id
            }
            CommentMutation::Reply { comment_id, body } => {
                ensure_thread(&mut tx, doc_id, comment_id).await?;
                insert_message(&mut tx, doc_id, comment_id, actor, body).await?;
                comment_id
            }
            CommentMutation::Edit {
                comment_id,
                message_id,
                body,
            } => {
                ensure_thread(&mut tx, doc_id, comment_id).await?;
                let ownership = message_ownership(&mut tx, comment_id, message_id).await?;
                ownership.authorize(actor, false)?;
                let mentions = validated_mentions(
                    &mut tx,
                    doc_id,
                    ownership.author_anon_id.is_some(),
                    body.mention_ids,
                    body.team_ids,
                )
                .await?;
                sqlx::query(
                    "UPDATE comment_messages SET body_md = $1, mentions = $2, edited_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     WHERE id = $3",
                )
                .bind(body.markdown)
                .bind(Json(mentions))
                .bind(message_id.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
                comment_id
            }
            CommentMutation::Delete {
                comment_id,
                message_id,
            } => {
                ensure_thread(&mut tx, doc_id, comment_id).await?;
                message_ownership(&mut tx, comment_id, message_id)
                    .await?
                    .authorize(actor, true)?;
                sqlx::query("DELETE FROM comment_messages WHERE id = $1")
                    .bind(message_id.to_string())
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                comment_id
            }
            CommentMutation::RefreshAnchor {
                comment_id,
                update,
                audit,
            } => {
                let result = match update {
                    CommentAnchorUpdate::Orphaned => sqlx::query(
                        "UPDATE comments SET anchor_orphaned = TRUE
                         WHERE doc_id = $1 AND id = $2 AND NOT anchor_orphaned",
                    )
                    .bind(doc_id.to_string())
                    .bind(comment_id.to_string())
                    .execute(&mut *tx)
                    .await,
                    CommentAnchorUpdate::Restored { start, end } => sqlx::query(
                        "UPDATE comments SET start_cursor = $1, end_cursor = $2,
                             start_container_id = $3, end_container_id = $4, anchor_orphaned = FALSE
                         WHERE doc_id = $5 AND id = $6
                           AND (start_cursor IS DISTINCT FROM $1 OR end_cursor IS DISTINCT FROM $2
                                OR start_container_id IS DISTINCT FROM $3 OR end_container_id IS DISTINCT FROM $4
                                OR anchor_orphaned)",
                    )
                    .bind(start.cursor)
                    .bind(end.cursor)
                    .bind(start.container_id)
                    .bind(end.container_id)
                    .bind(doc_id.to_string())
                    .bind(comment_id.to_string())
                    .execute(&mut *tx)
                    .await,
                }
                .map_err(db_error)?;
                changed = result.rows_affected() != 0;
                if changed {
                    Self::insert_audit_log_with(&mut *tx, audit.entry(doc_id, comment_id, actor))
                        .await?;
                }
                comment_id
            }
            CommentMutation::SetStatus { comment_id, status } => {
                let result = sqlx::query(
                    "UPDATE comments SET status = $1,
                         resolved_at = CASE WHEN $1 = 'resolved' THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') ELSE NULL END,
                         resolved_by_user_id = CASE WHEN $1 = 'resolved' THEN $2 ELSE NULL END
                     WHERE doc_id = $3 AND id = $4 AND status <> $1",
                )
                .bind(status.as_str())
                .bind(actor.user_id.map(|id| id.to_string()))
                .bind(doc_id.to_string())
                .bind(comment_id.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
                changed = result.rows_affected() != 0;
                if changed {
                    count_delta = match status {
                        CommentStatus::Open => 1,
                        CommentStatus::Resolved => -1,
                    };
                }
                comment_id
            }
        };
        if count_delta != 0 {
            sqlx::query(
                "UPDATE docs SET open_comments_count = open_comments_count + $1 WHERE id = $2",
            )
            .bind(count_delta)
            .bind(doc_id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        let rows = sqlx::query_as(SELECT_COMMENTS)
            .bind(doc_id.to_string())
            .bind(comment_id.to_string())
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
        let comment = group_threads(rows)?.pop().ok_or_else(missing_comment)?;
        tx.commit().await.map_err(db_error)?;
        Ok(CommentChange { comment, changed })
    }

    pub(in crate::store) async fn mention_targets(
        &self,
        doc_id: Uuid,
        query: &str,
        include_workspace: bool,
    ) -> Result<Vec<MentionTarget>, ServerError> {
        sqlx::query_as(
            "WITH candidates AS (
                 SELECT CAST(u.id AS TEXT) AS user_id, u.display_name, u.avatar_url, u.color_index,
                        (u.id = d.owner_id OR EXISTS (
                            SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = u.id
                        ) OR EXISTS (
                            SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id = g.team_id
                            WHERE g.doc_id = d.id AND tm.user_id = u.id
                        )) AS is_collaborator,
                        (u.oidc_issuer IS NOT NULL AND u.oidc_subject IS NOT NULL) AS is_workspace_user
                 FROM users u CROSS JOIN docs d
                 WHERE d.id = $1 AND (
                     $2 = '' OR CAST(u.id AS TEXT) = lower($2)
                     OR instr(lower(u.display_name), lower($2)) > 0
                     OR ($3 AND instr(lower(u.email), lower($2)) > 0)
                 )
             )
             SELECT user_id, display_name, avatar_url, color_index, is_collaborator FROM candidates
             WHERE is_collaborator OR ($3 AND is_workspace_user)
             ORDER BY is_collaborator DESC, lower(display_name), user_id
             LIMIT $4",
        )
        .bind(doc_id.to_string())
        .bind(query)
        .bind(include_workspace)
        .bind(i64::from(MAX_USER_SEARCH_LIMIT))
        .fetch_all(&self.read_pool)
        .await
        .map_err(db_error)
    }
}

async fn ensure_thread(
    conn: &mut SqliteConnection,
    doc_id: Uuid,
    comment_id: Uuid,
) -> Result<(), ServerError> {
    sqlx::query_scalar::<_, i32>("SELECT 1 FROM comments WHERE doc_id = $1 AND id = $2")
        .bind(doc_id.to_string())
        .bind(comment_id.to_string())
        .fetch_optional(conn)
        .await
        .map_err(db_error)?
        .ok_or_else(missing_comment)?;
    Ok(())
}

async fn message_ownership(
    conn: &mut SqliteConnection,
    comment_id: Uuid,
    message_id: Uuid,
) -> Result<MessageOwnership, ServerError> {
    sqlx::query_as(
        "SELECT CAST(m.author_user_id AS TEXT) AS author_user_id, m.author_anon_id,
                m.id = (SELECT id FROM comment_messages WHERE comment_id = $1
                        ORDER BY created_at, id LIMIT 1) AS is_root
         FROM comment_messages m WHERE m.comment_id = $1 AND m.id = $2",
    )
    .bind(comment_id.to_string())
    .bind(message_id.to_string())
    .fetch_optional(conn)
    .await
    .map_err(db_error)?
    .ok_or_else(missing_message)
}

async fn insert_message(
    conn: &mut SqliteConnection,
    doc_id: Uuid,
    comment_id: Uuid,
    actor: &CommentActor<'_>,
    body: CommentBody,
) -> Result<(), ServerError> {
    let mentions = validated_mentions(
        conn,
        doc_id,
        actor.user_id.is_none(),
        body.mention_ids,
        body.team_ids,
    )
    .await?;
    sqlx::query(
        "INSERT INTO comment_messages
         (id, comment_id, author_user_id, author_anon_id, author_name, body_md, mentions, author_token_id, created_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
    )
    .bind(Uuid::now_v7().to_string())
    .bind(comment_id.to_string())
    .bind(actor.user_id.map(|id| id.to_string()))
    .bind(actor.anon_id)
    .bind(actor.display_name)
    .bind(body.markdown)
    .bind(Json(mentions))
    .bind(actor.token_id.map(|id| id.to_string()))
    .execute(conn)
    .await
    .map_err(db_error)?;
    Ok(())
}

async fn validated_mentions(
    conn: &mut SqliteConnection,
    doc_id: Uuid,
    collaborators_only: bool,
    mut ids: Vec<Uuid>,
    team_ids: Vec<Uuid>,
) -> Result<Vec<Uuid>, ServerError> {
    if !team_ids.is_empty() {
        let expanded:Vec<sqlx::types::Text<Uuid>>=sqlx::query_scalar("SELECT DISTINCT CAST(user_id AS TEXT) FROM team_members WHERE team_id IN (SELECT value FROM json_each($1)) ORDER BY 1 LIMIT 200")
            .bind(sqlx::types::Json(team_ids)).fetch_all(&mut *conn).await.map_err(db_error)?;
        let mut seen: std::collections::HashSet<Uuid> = ids.iter().copied().collect();
        ids.extend(
            expanded
                .into_iter()
                .map(|u| u.0)
                .filter(|id| seen.insert(*id)),
        );
    }
    if ids.is_empty() {
        return Ok(ids);
    }
    let found = sqlx::query_scalar(
        "SELECT CAST(u.id AS TEXT) FROM users u WHERE u.id IN (SELECT value FROM json_each($1))
         AND (NOT $2 OR EXISTS (
             SELECT 1 FROM docs d WHERE d.id = $3 AND (d.owner_id = u.id OR EXISTS (
                 SELECT 1 FROM doc_members m WHERE m.doc_id = d.id AND m.user_id = u.id
             ) OR EXISTS (
                 SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id = g.team_id
                 WHERE g.doc_id = d.id AND tm.user_id = u.id
             ))
         ))",
    )
    .bind(Json(&ids))
    .bind(collaborators_only)
    .bind(doc_id.to_string())
    .fetch_all(conn)
    .await
    .map_err(db_error)?;
    Ok(retain_mentions(ids, found))
}
