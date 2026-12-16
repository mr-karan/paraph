use super::{team_db_error, DbStore};
use crate::error::ServerError;
use serde::{Deserialize, Serialize};
use sqlx::{types::Text, FromRow};
use uuid::Uuid;

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TeamSummary {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub color_index: i16,
    pub oidc_group_name: Option<String>,
    pub member_count: i64,
    pub is_member: bool,
    pub team_role: Option<String>,
    pub created_at: String,
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TeamMember {
    team_id: String,
    user_id: String,
    email: String,
    display_name: String,
    avatar_url: Option<String>,
    color_index: i16,
    role: String,
    source: String,
    created_at: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TeamInput {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub color_index: Option<i16>,
    #[serde(default, deserialize_with = "present")]
    pub oidc_group_name: Option<Option<String>>,
}
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TeamGrant {
    doc_id: String,
    team_id: String,
    team_slug: String,
    team_name: String,
    color_index: i16,
    member_count: i64,
    role: String,
    created_at: String,
}

pub(crate) fn missing() -> ServerError {
    ServerError::NotFound {
        code: "NOT_FOUND",
        message: "record was not found".into(),
    }
}
pub(crate) fn invalid(code: &'static str, message: &str) -> ServerError {
    ServerError::InvalidInput {
        code,
        message: message.into(),
    }
}

fn like_pattern(query: &str) -> String {
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn team_error(err: sqlx::Error) -> ServerError {
    if let Some(db) = err.as_database_error() {
        if db.is_unique_violation() {
            return if db.constraint() == Some("teams_oidc_group_name_key")
                || db.message().contains("teams.oidc_group_name")
            {
                ServerError::Conflict {
                    code: "OIDC_GROUP_CONFLICT",
                    message: "group is already bound to a team".into(),
                }
            } else {
                ServerError::Conflict {
                    code: "TEAM_SLUG_CONFLICT",
                    message: "team slug is already in use".into(),
                }
            };
        }
        if db.is_foreign_key_violation() {
            return missing();
        }
    }
    team_db_error(err)
}

impl DbStore {
    pub(crate) async fn teams(
        &self,
        user: Uuid,
        q: &str,
        mine: bool,
        team: Option<Uuid>,
    ) -> Result<Vec<TeamSummary>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as("SELECT CAST(t.id AS TEXT) AS id,t.slug,t.name,t.description,t.color_index,t.oidc_group_name,
                (SELECT COUNT(*) FROM team_members x WHERE x.team_id=t.id) AS member_count,
                m.role IS NOT NULL AS is_member,m.role AS team_role,CAST(t.created_at AS TEXT) AS created_at
                FROM teams t LEFT JOIN team_members m ON m.team_id=t.id AND m.user_id=$1
                WHERE (NOT $2 OR m.role IS NOT NULL) AND (lower(t.name) LIKE lower($3) ESCAPE '\\' OR lower(t.slug) LIKE lower($3) ESCAPE '\\')
                AND t.id=COALESCE($4,t.id) ORDER BY lower(t.name),t.slug")
            .bind(id(user)).bind(mine).bind(like_pattern(q)).bind(team.map(id)).fetch_all(pool).await.map_err(team_db_error)
        })
    }

    pub(crate) async fn team_members(
        &self,
        team: Uuid,
        user: Option<Uuid>,
    ) -> Result<Vec<TeamMember>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as("SELECT CAST(m.team_id AS TEXT) AS team_id, CAST(u.id AS TEXT) AS user_id,u.email,u.display_name,u.avatar_url,u.color_index,m.role,m.source,CAST(m.created_at AS TEXT) AS created_at
            FROM team_members m JOIN users u ON u.id=m.user_id WHERE m.team_id=$1 AND m.user_id=COALESCE($2,m.user_id) ORDER BY lower(u.display_name),u.id")
            .bind(id(team)).bind(user.map(id)).fetch_all(pool).await.map_err(team_db_error)
        })
    }

    pub(crate) async fn save_team(
        &self,
        actor: Uuid,
        team: Option<Uuid>,
        input: TeamInput,
    ) -> Result<Uuid, ServerError> {
        let name = input.name.map(|s| s.trim().to_owned());
        if name.as_deref() == Some("") || (team.is_none() && name.is_none()) {
            return Err(invalid("INVALID_TEAM_NAME", "team name is required"));
        }
        if name.as_ref().is_some_and(|name| name.chars().count() > 80) {
            return Err(invalid(
                "INVALID_TEAM_NAME",
                "team name must fit within 80 characters",
            ));
        }
        if input
            .description
            .as_ref()
            .is_some_and(|desc| desc.chars().count() > 500)
        {
            return Err(invalid(
                "INVALID_DESCRIPTION",
                "team description must fit within 500 characters",
            ));
        }
        if input.color_index.is_some_and(|x| !(0..=7).contains(&x)) {
            return Err(invalid(
                "INVALID_COLOR",
                "colorIndex must be between 0 and 7",
            ));
        }
        let mut slug = input
            .slug
            .as_deref()
            .map(super::validate_slug)
            .transpose()?;
        if slug.is_none() && team.is_none() {
            let raw = name
                .as_deref()
                .unwrap_or_default()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-")
                .to_ascii_lowercase();
            slug = Some(super::validate_slug(&raw)?);
        }
        let set_group = input.oidc_group_name.is_some();
        let group = input
            .oidc_group_name
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        database!(self, write_pool, |pool, id, now| {
            if let Some(team) = team {
                let n=sqlx::query("UPDATE teams SET name=COALESCE($1,name),slug=COALESCE($2,slug),description=COALESCE($3,description),color_index=COALESCE($4,color_index),
                    oidc_group_name=CASE WHEN $5 THEN $6 ELSE oidc_group_name END, updated_at=$7 WHERE id=$8")
                    .bind(name).bind(slug).bind(input.description).bind(input.color_index).bind(set_group).bind(group).bind(now()).bind(id(team)).execute(pool).await.map_err(team_error)?;
                if n.rows_affected() == 0 {
                    return Err(missing());
                }
                Ok(team)
            } else {
                let team = Uuid::now_v7();
                sqlx::query("INSERT INTO teams(id,name,slug,description,color_index,oidc_group_name,created_by) VALUES($1,$2,$3,$4,$5,$6,$7)")
                    .bind(id(team)).bind(name).bind(slug).bind(input.description.unwrap_or_default()).bind(input.color_index.unwrap_or_default()).bind(group).bind(id(actor)).execute(pool).await.map_err(team_error)?;
                Ok(team)
            }
        })
    }

    pub(crate) async fn change_membership(
        &self,
        team: Uuid,
        change: TeamChange<'_>,
    ) -> Result<Vec<Uuid>, ServerError> {
        database!(self, write_pool, |pool, id, _now| {
            let mut tx = pool.begin().await.map_err(team_db_error)?;
            let result=match change {
                TeamChange::Delete => sqlx::query("UPDATE teams SET id=id WHERE id=$1").bind(id(team)).execute(&mut *tx).await,
                TeamChange::Remove(user)=>sqlx::query("DELETE FROM team_members WHERE team_id=$1 AND user_id=$2").bind(id(team)).bind(id(user)).execute(&mut *tx).await,
                TeamChange::Add(user,role)=>sqlx::query("INSERT INTO team_members(team_id,user_id,role,source) VALUES($1,$2,$3,'manual') ON CONFLICT(team_id,user_id) DO UPDATE SET role=excluded.role,source='manual'").bind(id(team)).bind(id(user)).bind(role).execute(&mut *tx).await,
            }.map_err(team_error)?;
            if result.rows_affected() == 0 {
                return Err(missing());
            }
            let docs: Vec<Text<Uuid>> = sqlx::query_scalar(
                "SELECT CAST(doc_id AS TEXT) FROM doc_team_grants WHERE team_id=$1",
            )
            .bind(id(team))
            .fetch_all(&mut *tx)
            .await
            .map_err(team_db_error)?;
            if matches!(change, TeamChange::Delete) {
                sqlx::query("DELETE FROM teams WHERE id=$1")
                    .bind(id(team))
                    .execute(&mut *tx)
                    .await
                    .map_err(team_db_error)?;
            }
            tx.commit().await.map_err(team_db_error)?;
            Ok(docs.into_iter().map(|id| id.0).collect())
        })
    }

    pub(crate) async fn team_grants(
        &self,
        doc: Uuid,
        team: Option<Uuid>,
    ) -> Result<Vec<TeamGrant>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as("SELECT CAST(g.doc_id AS TEXT) AS doc_id,CAST(t.id AS TEXT) AS team_id,t.slug AS team_slug,t.name AS team_name,t.color_index,
                (SELECT COUNT(*) FROM team_members m WHERE m.team_id=t.id) AS member_count,g.role,CAST(g.created_at AS TEXT) AS created_at
                FROM doc_team_grants g JOIN teams t ON t.id=g.team_id WHERE g.doc_id=$1 AND t.id=COALESCE($2,t.id) ORDER BY t.slug")
                .bind(id(doc)).bind(team.map(id)).fetch_all(pool).await.map_err(team_db_error)
        })
    }

    pub(crate) async fn change_grant(
        &self,
        doc: Uuid,
        team: Uuid,
        actor: Uuid,
        change: GrantChange<'_>,
    ) -> Result<(), ServerError> {
        database!(self, write_pool, |pool, id, _now| {
            let result = match change {
                GrantChange::Set(role, if_missing) => sqlx::query(
                    "INSERT INTO doc_team_grants(doc_id,team_id,role,added_by) VALUES($1,$2,$3,$4)
                    ON CONFLICT(doc_id,team_id) DO UPDATE SET role=excluded.role WHERE NOT $5",
                )
                .bind(id(doc))
                .bind(id(team))
                .bind(role)
                .bind(id(actor))
                .bind(if_missing)
                .execute(pool)
                .await,
                GrantChange::Update(role) => {
                    sqlx::query("UPDATE doc_team_grants SET role=$1 WHERE doc_id=$2 AND team_id=$3")
                        .bind(role)
                        .bind(id(doc))
                        .bind(id(team))
                        .execute(pool)
                        .await
                }
                GrantChange::Remove => {
                    sqlx::query("DELETE FROM doc_team_grants WHERE doc_id=$1 AND team_id=$2")
                        .bind(id(doc))
                        .bind(id(team))
                        .execute(pool)
                        .await
                }
            }
            .map_err(team_error)?;
            if result.rows_affected() == 0 && !matches!(change, GrantChange::Set(_, true)) {
                return Err(missing());
            }
            Ok(())
        })
    }
}
pub(crate) enum TeamChange<'a> {
    Delete,
    Remove(Uuid),
    Add(Uuid, &'a str),
}
pub(crate) enum GrantChange<'a> {
    Set(&'a str, bool),
    Update(&'a str),
    Remove,
}
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdminUser {
    id: String,
    email: String,
    display_name: String,
    avatar_url: Option<String>,
    color_index: i16,
    is_instance_admin: bool,
    auth_method: String,
    active_session_count: i64,
    created_at: String,
    last_seen_at: Option<String>,
    teams: sqlx::types::Json<serde_json::Value>,
}
impl DbStore {
    pub(crate) async fn admin_users(
        &self,
        q: &str,
        limit: u32,
        offset: u32,
        user: Option<Uuid>,
    ) -> Result<(Vec<AdminUser>, i64), ServerError> {
        let teams=match self {
            Self::Postgres(_)=>"(SELECT COALESCE(json_agg(json_build_object('id',t.id,'name',t.name,'slug',t.slug,'colorIndex',t.color_index) ORDER BY t.slug),'[]')",
            Self::Sqlite(_)=>"(SELECT json_group_array(json_object('id',t.id,'name',t.name,'slug',t.slug,'colorIndex',t.color_index) ORDER BY t.slug)",
        };
        let filter=" FROM users u WHERE (lower(u.email) LIKE lower($1) ESCAPE '\\' OR lower(u.display_name) LIKE lower($1) ESCAPE '\\') AND u.id=COALESCE($2,u.id)";
        let sql=format!("SELECT CAST(u.id AS TEXT) AS id,u.email,u.display_name,u.avatar_url,u.color_index,u.is_instance_admin,
           CASE WHEN u.oidc_subject IS NULL THEN 'local' WHEN u.password_hash IS NULL THEN 'oidc' ELSE 'both' END AS auth_method,
           (SELECT COUNT(*) FROM sessions s WHERE s.user_id=u.id AND s.revoked_at IS NULL AND s.expires_at>$3) AS active_session_count,
           CAST(u.created_at AS TEXT) AS created_at,CAST(u.last_seen_at AS TEXT) AS last_seen_at,
           {teams} FROM teams t JOIN team_members m ON m.team_id=t.id WHERE m.user_id=u.id) AS teams
           {filter} ORDER BY lower(u.email),u.id LIMIT $4 OFFSET $5");
        // SQLite assigns parameter positions by first appearance for named parameters.
        let sql = if matches!(self, Self::Sqlite(_)) {
            sql.replace('$', "?")
        } else {
            sql
        };
        database!(self, read_pool, |pool, id, now| {
            let pattern = like_pattern(q);
            let total = sqlx::query_scalar(&format!("SELECT COUNT(*){filter}"))
                .bind(&pattern)
                .bind(user.map(id))
                .fetch_one(pool)
                .await
                .map_err(team_db_error)?;
            let rows = sqlx::query_as(&sql)
                .bind(pattern)
                .bind(user.map(id))
                .bind(now())
                .bind(i64::from(limit))
                .bind(i64::from(offset))
                .fetch_all(pool)
                .await
                .map_err(team_db_error)?;
            Ok((rows, total))
        })
    }
    pub(crate) async fn overview_counts(&self) -> Result<(i64, i64, i64, i64), ServerError> {
        database!(self, read_pool, |pool, _id, now| {
            sqlx::query_as("SELECT (SELECT COUNT(*) FROM users),(SELECT COUNT(*) FROM sessions WHERE revoked_at IS NULL AND expires_at>$1),(SELECT COUNT(*) FROM docs WHERE trashed_at IS NULL),(SELECT COUNT(*) FROM teams)").bind(now()).fetch_one(pool).await.map_err(team_db_error)
        })
    }
    pub(crate) async fn revoke_sessions(&self, user: Uuid) -> Result<u64, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            Ok(sqlx::query("UPDATE sessions SET revoked_at=$1 WHERE user_id=$2 AND revoked_at IS NULL AND expires_at>$1").bind(now()).bind(id(user)).execute(pool).await.map_err(team_db_error)?.rows_affected())
        })
    }

    pub(crate) async fn set_admin(
        &self,
        user: Uuid,
        admin: bool,
        config: &crate::Config,
    ) -> Result<(), ServerError> {
        if let Self::Postgres(db) = self {
            let current: Option<bool> =
                sqlx::query_scalar("SELECT is_instance_admin FROM users WHERE id=$1")
                    .bind(user)
                    .fetch_optional(&db.pool)
                    .await
                    .map_err(team_db_error)?;
            if current.ok_or_else(missing)? == admin {
                return Ok(());
            }
        }
        let local_email = config
            .auth
            .local_admin_email
            .as_deref()
            .filter(|_| config.auth.local_admin_enabled())
            .map(str::trim);
        let issuer = config.oidc.as_ref().map(|oidc| oidc.issuer_url.trim());
        let lock = match self {
            Self::Postgres(_) => "LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE",
            Self::Sqlite(_) => "UPDATE users SET is_instance_admin=is_instance_admin WHERE FALSE",
        };
        database!(self, write_pool, |pool, id, _now| {
            let mut tx = pool.begin().await.map_err(team_db_error)?;
            sqlx::query(lock)
                .execute(&mut *tx)
                .await
                .map_err(team_db_error)?;
            let result = sqlx::query(
                "UPDATE users SET is_instance_admin=$1 WHERE id=$2
                 AND ($1 OR NOT is_instance_admin OR EXISTS (
                     SELECT 1 FROM users WHERE id<>$2 AND is_instance_admin AND (
                         (id=$3 AND $4)
                         OR (lower(email)=lower($5) AND password_hash <> ''
                             AND oidc_issuer IS NULL AND oidc_subject IS NULL)
                         OR (oidc_issuer=$6 AND oidc_subject <> '')
                     )
                 ))",
            )
            .bind(admin)
            .bind(id(user))
            .bind(id(super::DEFAULT_OWNER_ID))
            .bind(config.auth.dev_open_access)
            .bind(local_email)
            .bind(issuer)
            .execute(&mut *tx)
            .await
            .map_err(team_db_error)?;
            if result.rows_affected() == 0 {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1)")
                        .bind(id(user))
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(team_db_error)?;
                return Err(if exists {
                    ServerError::Conflict {
                        code: "LAST_ADMIN",
                        message: "at least one instance administrator must remain".into(),
                    }
                } else {
                    missing()
                });
            }
            tx.commit().await.map_err(team_db_error)
        })
    }
    pub(crate) async fn sync_oidc_teams(
        &self,
        user: Uuid,
        groups: &[String],
    ) -> Result<Vec<Uuid>, ServerError> {
        let matching = match self {
            Self::Postgres(_) => "SELECT jsonb_array_elements_text($2)",
            Self::Sqlite(_) => "SELECT value FROM json_each($2)",
        };
        let remove = format!(
            "DELETE FROM team_members
             WHERE user_id=$1 AND source='oidc' AND team_id NOT IN (
                 SELECT id FROM teams WHERE oidc_group_name IN ({matching})
             ) RETURNING CAST(team_id AS TEXT)"
        );
        let add = format!(
            "INSERT INTO team_members(user_id,team_id,source)
             SELECT $1,id,'oidc' FROM teams WHERE oidc_group_name IN ({matching})
             ON CONFLICT(team_id,user_id) DO NOTHING RETURNING CAST(team_id AS TEXT)"
        );
        database!(self, write_pool, |pool, id, _now| {
            let mut tx = pool.begin().await.map_err(team_db_error)?;
            let mut changed = Vec::new();
            for sql in [&remove, &add] {
                let teams: Vec<Text<Uuid>> = sqlx::query_scalar(sql)
                    .bind(id(user))
                    .bind(sqlx::types::Json(groups))
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(team_db_error)?;
                changed.extend(teams.into_iter().map(|id| id.0));
            }
            let affected: Vec<Text<Uuid>> = if changed.is_empty() {
                Vec::new()
            } else {
                let docs=match self {
                    Self::Postgres(_)=>"SELECT DISTINCT CAST(doc_id AS TEXT) FROM doc_team_grants WHERE team_id IN (SELECT CAST(jsonb_array_elements_text($1) AS UUID))",
                    Self::Sqlite(_)=>"SELECT DISTINCT doc_id FROM doc_team_grants WHERE team_id IN (SELECT value FROM json_each($1))",
                };
                sqlx::query_scalar(docs)
                    .bind(sqlx::types::Json(changed))
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(team_db_error)?
            };
            tx.commit().await.map_err(team_db_error)?;
            Ok(affected.into_iter().map(|id| id.0).collect())
        })
    }
    pub(crate) async fn team_reviewers(
        &self,
        doc: Uuid,
        teams: &[Uuid],
    ) -> Result<Vec<Uuid>, ServerError> {
        let selected = match self {
            Self::Postgres(_) => "SELECT CAST(jsonb_array_elements_text($2) AS UUID)",
            Self::Sqlite(_) => "SELECT value FROM json_each($2)",
        };
        let sql = format!("SELECT DISTINCT CAST(m.user_id AS TEXT)
            FROM team_members m JOIN docs d ON d.id=$1 WHERE m.team_id IN ({selected})
            AND (d.owner_id=m.user_id OR EXISTS (
                SELECT 1 FROM doc_members dm WHERE dm.doc_id=d.id AND dm.user_id=m.user_id AND dm.role <> 'view'
            ) OR EXISTS (
                SELECT 1 FROM doc_team_grants g JOIN team_members tm ON tm.team_id=g.team_id
                WHERE g.doc_id=d.id AND tm.user_id=m.user_id AND g.role <> 'view'
            )) ORDER BY 1 LIMIT 100");
        database!(self, read_pool, |pool, id, _now| {
            let ids: Vec<Text<Uuid>> = sqlx::query_scalar(&sql)
                .bind(id(doc))
                .bind(sqlx::types::Json(teams))
                .fetch_all(pool)
                .await
                .map_err(team_db_error)?;
            Ok(ids.into_iter().map(|id| id.0).collect())
        })
    }
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MentionTeamTarget {
    team_id: String,
    slug: String,
    name: String,
    color_index: i16,
    member_count: i64,
    has_doc_access: bool,
}

impl DbStore {
    pub(crate) async fn mention_teams(
        &self,
        doc: Uuid,
        q: &str,
        workspace: bool,
    ) -> Result<Vec<MentionTeamTarget>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as("SELECT CAST(t.id AS TEXT) AS team_id,t.slug,t.name,t.color_index,
              (SELECT COUNT(*) FROM team_members m WHERE m.team_id=t.id) AS member_count,g.doc_id IS NOT NULL AS has_doc_access
              FROM teams t LEFT JOIN doc_team_grants g ON g.team_id=t.id AND g.doc_id=$1
              WHERE (g.doc_id IS NOT NULL OR $2) AND (lower(t.name) LIKE lower($3) ESCAPE '\\' OR lower(t.slug) LIKE lower($3) ESCAPE '\\')
              ORDER BY lower(t.name),t.slug LIMIT 20").bind(id(doc)).bind(workspace).bind(like_pattern(q)).fetch_all(pool).await.map_err(team_db_error)
        })
    }
}
