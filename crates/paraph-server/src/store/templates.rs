use super::{DbStore, ServerError, Uuid};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TemplateItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub body_md: String,
    #[sqlx(default)]
    pub builtin: bool,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
    pub created_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Changes {
    pub name: Option<String>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub body_md: Option<String>,
}

pub(crate) fn missing() -> ServerError {
    ServerError::NotFound {
        code: "TEMPLATE_NOT_FOUND",
        message: "template was not found".into(),
    }
}

fn db_error(source: sqlx::Error) -> ServerError {
    ServerError::DbQuery {
        context: "template operation",
        source,
    }
}

macro_rules! fields {
    () => {
        "CAST(id AS TEXT) id, name, description, category, body_md, CAST(team_id AS TEXT) team_id,
        (SELECT teams.name FROM teams WHERE teams.id=templates.team_id) team_name,
        CAST(created_by AS TEXT) created_by, created_at, updated_at"
    };
}

impl DbStore {
    pub(crate) async fn visible_templates(
        &self,
        user: Uuid,
        admin: bool,
        team: Option<Uuid>,
        key: Option<Uuid>,
    ) -> Result<Vec<TemplateItem>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(concat!("SELECT ",fields!()," FROM templates
                WHERE (team_id IS NULL OR team_id IN (SELECT team_id FROM team_members WHERE user_id=$1) OR $2)
                AND ($3 OR team_id=$4) AND id=COALESCE($5,id)
                ORDER BY lower(name),id"))
                .bind(id(user)).bind(admin).bind(team.is_none()).bind(team.map(id)).bind(key.map(id))
                .fetch_all(pool).await.map_err(db_error)
        })
    }

    pub(crate) async fn insert_template(
        &self,
        user: Uuid,
        team: Option<Uuid>,
        fields: Changes,
    ) -> Result<TemplateItem, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            sqlx::query_as(concat!("INSERT INTO templates(id,name,description,category,body_md,team_id,created_by,created_at,updated_at)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$8) RETURNING ",fields!()))
                .bind(id(Uuid::now_v7())).bind(fields.name).bind(fields.description.unwrap_or_default())
                .bind(fields.category.unwrap_or_else(||"custom".into())).bind(fields.body_md)
                .bind(team.map(id)).bind(id(user)).bind(now()).fetch_one(pool).await.map_err(db_error)
        })
    }

    pub(crate) async fn update_template(
        &self,
        key: Uuid,
        fields: Changes,
    ) -> Result<TemplateItem, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            sqlx::query_as(concat!("UPDATE templates SET name=COALESCE($1,name),description=COALESCE($2,description),
                category=COALESCE($3,category),body_md=COALESCE($4,body_md),updated_at=$5 WHERE id=$6 RETURNING ",fields!()))
                .bind(fields.name).bind(fields.description).bind(fields.category).bind(fields.body_md).bind(now()).bind(id(key))
                .fetch_optional(pool).await.map_err(db_error)?.ok_or_else(missing)
        })
    }

    pub(crate) async fn delete_template(&self, key: Uuid) -> Result<(), ServerError> {
        database!(self, write_pool, |pool, id, _now| {
            if sqlx::query("DELETE FROM templates WHERE id=$1")
                .bind(id(key))
                .execute(pool)
                .await
                .map_err(db_error)?
                .rows_affected()
                == 0
            {
                return Err(missing());
            }
            Ok(())
        })
    }
}
