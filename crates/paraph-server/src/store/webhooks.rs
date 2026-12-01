use super::{
    notifications::{db_error, Kind},
    DbStore, ServerError, Uuid,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Copy, Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Format {
    Generic,
    Slack,
    Discord,
}
impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Slack => "slack",
            Self::Discord => "discord",
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Changes {
    pub name: Option<String>,
    pub url: Option<String>,
    pub format: Option<Format>,
    pub events: Option<Vec<Kind>>,
    pub enabled: Option<bool>,
}
#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Hook {
    pub id: String,
    pub name: String,
    pub url: String,
    pub format: String,
    #[serde(skip_serializing)]
    pub secret: String,
    #[sqlx(try_from = "EventText")]
    pub events: Vec<Kind>,
    pub enabled: bool,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_delivered_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}
#[derive(sqlx::Type)]
#[sqlx(transparent)]
struct EventText(String);
impl TryFrom<EventText> for Vec<Kind> {
    type Error = serde_json::Error;
    fn try_from(s: EventText) -> Result<Self, Self::Error> {
        serde_json::from_str(&s.0)
    }
}
macro_rules! fields {
    () => {
        "CAST(id AS TEXT) id,name,url,format,secret,events,enabled,last_status_code,last_error,last_delivered_at,created_at,updated_at"
    };
}
pub(crate) fn missing() -> ServerError {
    ServerError::NotFound {
        code: "NOT_FOUND",
        message: "webhook does not exist".into(),
    }
}
impl DbStore {
    pub(crate) async fn hooks(&self, key: Option<Uuid>) -> Result<Vec<Hook>, ServerError> {
        database!(self, read_pool, |pool, id, _now| {
            sqlx::query_as(concat!(
                "SELECT ",
                fields!(),
                " FROM webhooks WHERE id=COALESCE($1,id) ORDER BY created_at,id"
            ))
            .bind(key.map(id))
            .fetch_all(pool)
            .await
            .map_err(db_error)
        })
    }
    pub(crate) async fn save_hook(
        &self,
        key: Uuid,
        c: Changes,
        create: Option<(Uuid, &str)>,
    ) -> Result<Hook, ServerError> {
        let format = c.format.map(Format::name);
        let events = c.events.map(|e| serde_json::json!(e).to_string());
        database!(self, write_pool, |pool, id, now| {
            if let Some((actor, secret)) = create {
                sqlx::query_as(concat!("INSERT INTO webhooks(id,name,url,format,events,enabled,created_by,secret,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9) RETURNING ",fields!()))
                .bind(id(key))
                .bind(c.name)
                .bind(c.url)
                .bind(format)
                .bind(events)
                .bind(c.enabled.unwrap_or(true))
                .bind(id(actor))
                .bind(secret)
                .bind(now())
                .fetch_one(pool)
                .await
                .map_err(db_error)
            } else {
                sqlx::query_as(concat!("UPDATE webhooks SET name=COALESCE($2,name),url=COALESCE($3,url),format=COALESCE($4,format),events=COALESCE($5,events),enabled=COALESCE($6,enabled),updated_at=$7 WHERE id=$1 RETURNING ",fields!()))
                .bind(id(key))
                .bind(c.name)
                .bind(c.url)
                .bind(format)
                .bind(events)
                .bind(c.enabled)
                .bind(now())
                .fetch_optional(pool)
                .await
                .map_err(db_error)?
                .ok_or_else(missing)
            }
        })
    }
    pub(crate) async fn delete_hook(&self, key: Uuid) -> Result<(), ServerError> {
        database!(self, write_pool, |pool, id, _now| {
            if sqlx::query("DELETE FROM webhooks WHERE id=$1")
                .bind(id(key))
                .execute(pool)
                .await
                .map_err(db_error)?
                .rows_affected()
                == 0
            {
                Err(missing())
            } else {
                Ok(())
            }
        })
    }
    pub(crate) async fn hook_result(
        &self,
        key: Uuid,
        status: Option<i32>,
        error: Option<&str>,
    ) -> Result<Hook, ServerError> {
        database!(self, write_pool, |pool, id, now| {
            sqlx::query_as(concat!("UPDATE webhooks SET last_status_code=$2,last_error=$3,last_delivered_at=$4 WHERE id=$1 RETURNING ",fields!()))
                .bind(id(key))
                .bind(status)
                .bind(error)
                .bind(now())
                .fetch_optional(pool)
                .await
                .map_err(db_error)?
                .ok_or_else(missing)
        })
    }
}
