use super::DbStore;
use crate::ServerError;
use paraph_core::Role;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ApiTokenRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub token_prefix: String,
    pub role_ceiling: String,
    pub scope_type: String,
    pub scope_team_id: Option<String>,
    pub scope_doc_id: Option<String>,
    pub scope_team_name: Option<String>,
    pub scope_doc_title: Option<String>,
    pub allow_admin: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedApiToken {
    pub name: String,
    pub id: Uuid,
    pub hash: Vec<u8>,
    pub expires_at: Option<OffsetDateTime>,
    pub role_ceiling: Role,
    pub team_id: Option<Uuid>,
    pub doc_id: Option<Uuid>,
    pub allow_admin: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CreateToken {
    pub name: String,
    pub role_ceiling: Role,
    pub scope_type: Option<String>,
    pub scope_team_id: Option<Uuid>,
    pub scope_doc_id: Option<Uuid>,
    #[serde(default)]
    pub allow_admin: bool,
    pub expires_in_days: Option<u32>,
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdminApiTokenRecord {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub token: ApiTokenRecord,
    user_email: String,
    user_display_name: String,
}
fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "API token",
        source,
    }
}
fn uuid(s: &str) -> Result<Uuid, ServerError> {
    Uuid::parse_str(s).map_err(|e| ServerError::Storage(e.to_string()))
}
impl DbStore {
    pub(crate) async fn token_records(
        &self,
        user: Option<Uuid>,
        token: Option<Uuid>,
        include_revoked: bool,
    ) -> Result<Vec<AdminApiTokenRecord>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as("SELECT CAST(t.id AS TEXT) id, CAST(t.user_id AS TEXT) user_id,t.name,t.token_prefix,t.role_ceiling,t.scope_type,
                CAST(t.scope_team_id AS TEXT) scope_team_id,CAST(t.scope_doc_id AS TEXT) scope_doc_id,teams.name scope_team_name,docs.title scope_doc_title,
                t.allow_admin,t.expires_at,t.last_used_at,t.created_at,t.revoked_at,
                u.email user_email,u.display_name user_display_name FROM api_tokens t JOIN users u ON u.id=t.user_id LEFT JOIN teams ON teams.id=t.scope_team_id LEFT JOIN docs ON docs.id=t.scope_doc_id
                WHERE t.user_id=COALESCE($1,t.user_id) AND t.id=COALESCE($2,t.id) AND ($3 OR t.revoked_at IS NULL) ORDER BY t.created_at DESC")
                .bind(user.map(id))
                .bind(token.map(id))
                .bind(include_revoked)
                .fetch_all(pool)
                .await
                .map_err(db_error)
        })
    }
    pub(crate) async fn insert_token(
        &self,
        user: Uuid,
        request: &CreateToken,
        raw: &str,
    ) -> Result<ApiTokenRecord, ServerError> {
        self.insert_token_with_id(Uuid::now_v7(), user, request, raw)
            .await
    }

    pub(super) async fn insert_token_with_id(
        &self,
        key: Uuid,
        user: Uuid,
        request: &CreateToken,
        raw: &str,
    ) -> Result<ApiTokenRecord, ServerError> {
        let expiry = request
            .expires_in_days
            .map(|n| OffsetDateTime::now_utc() + Duration::days(n.into()));
        database!(self, write_pool, |pool, id, now, ts| {
            sqlx::query("INSERT INTO api_tokens(id,user_id,name,token_prefix,token_hash,role_ceiling,scope_type,scope_team_id,scope_doc_id,allow_admin,expires_at,created_by,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$2,$12)")
                .bind(id(key))
                .bind(id(user))
                .bind(request.name.trim())
                .bind(&raw[..16])
                .bind(crate::auth::tokens::sha256_bytes(raw))
                .bind(super::role_to_db_str(request.role_ceiling))
                .bind(request.scope_type.as_deref().unwrap_or("all"))
                .bind(request.scope_team_id.map(id))
                .bind(request.scope_doc_id.map(id))
                .bind(request.allow_admin)
                .bind(expiry.map(ts))
                .bind(now())
                .execute(pool)
                .await
                .map_err(db_error)?;
        });
        self.token_records(Some(user), Some(key), false)
            .await?
            .pop()
            .map(|r| r.token)
            .ok_or_else(super::teams::missing)
    }
    pub(crate) async fn revoke_token(
        &self,
        key: Uuid,
        owner: Option<Uuid>,
    ) -> Result<Option<Vec<u8>>, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            sqlx::query_scalar("UPDATE api_tokens SET revoked_at=COALESCE(revoked_at,$1) WHERE id=$2 AND user_id=COALESCE($3,user_id) RETURNING token_hash").bind(now()).bind(id(key)).bind(owner.map(id)).fetch_optional(pool).await.map_err(db_error)
        })
    }
    pub(crate) async fn authenticate_token(
        &self,
        hash: &[u8],
    ) -> Result<Option<(Uuid, AuthenticatedApiToken)>, ServerError> {
        #[derive(FromRow)]
        struct TokenRow {
            name: String,
            id: String,
            user_id: String,
            role_ceiling: String,
            team_id: Option<String>,
            doc_id: Option<String>,
            allow_admin: bool,
            expires_at: Option<OffsetDateTime>,
            last_used_at: Option<OffsetDateTime>,
        }
        let row: Option<TokenRow> = database!(self, read_pool, |pool, _id, now| {
            sqlx::query_as(
                "SELECT CAST(id AS TEXT) id, CAST(user_id AS TEXT) user_id, name, role_ceiling,
                     CAST(scope_team_id AS TEXT) team_id, CAST(scope_doc_id AS TEXT) doc_id,
                     allow_admin, expires_at, last_used_at
                 FROM api_tokens WHERE token_hash=$1 AND revoked_at IS NULL
                     AND (expires_at IS NULL OR expires_at > $2)",
            )
            .bind(hash)
            .bind(now())
            .fetch_optional(pool)
            .await
            .map_err(db_error)?
        });
        let Some(row) = row else { return Ok(None) };
        let threshold = OffsetDateTime::now_utc() - Duration::seconds(60);
        if row.last_used_at.is_none_or(|last| last <= threshold) {
            database!(self, write_pool, |pool, _id, now, ts| {
                sqlx::query(
                    "UPDATE api_tokens SET last_used_at=$1 WHERE token_hash=$2
                            AND (last_used_at IS NULL OR last_used_at <= $3)",
                )
                .bind(now())
                .bind(hash)
                .bind(ts(threshold))
                .execute(pool)
                .await
                .map_err(db_error)?;
            });
        }
        Ok(Some((
            uuid(&row.user_id)?,
            AuthenticatedApiToken {
                id: uuid(&row.id)?,
                name: row.name,
                hash: hash.to_vec(),
                expires_at: row.expires_at,
                role_ceiling: super::parse_db_role(&row.role_ceiling)?,
                team_id: row.team_id.as_deref().map(uuid).transpose()?,
                doc_id: row.doc_id.as_deref().map(uuid).transpose()?,
                allow_admin: row.allow_admin,
            },
        )))
    }
}
