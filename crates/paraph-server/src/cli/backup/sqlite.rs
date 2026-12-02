use std::future::poll_fn;
use std::io::Write;

use argon2::password_hash::Encoding;
use serde_json::{Map, Value};
use sqlx::sqlite::{SqliteConnection, SqliteRow};
use sqlx::{QueryBuilder, Row};

use super::{check_columns, decode_blob, invalid, RestoreRows, Table, TABLES};
use crate::cli::ArchiveResult;
use crate::store::{DEFAULT_OWNER_EMAIL, DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME};

pub(super) async fn dump(
    tx: &mut SqliteConnection,
    table: &Table,
    out: &mut impl Write,
) -> ArchiveResult<u64> {
    let columns = columns(tx, table).await?;
    let query = format!("SELECT * FROM {} t ORDER BY {}", table.name, table.key);
    let mut rows = sqlx::query(&query).fetch(tx);
    let mut count = 0;
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx))
        .await
        .transpose()?
    {
        let mut data = Map::new();
        for (name, kind) in &columns {
            data.insert(name.clone(), encode_value(&row, name, *kind)?);
        }
        serde_json::to_writer(&mut *out, &data)?;
        out.write_all(b"\n")?;
        count += 1;
    }
    Ok(count)
}

#[derive(Clone, Copy)]
enum Kind {
    Integer,
    Boolean,
    Text,
    Blob,
}

async fn columns(tx: &mut SqliteConnection, table: &Table) -> ArchiveResult<Vec<(String, Kind)>> {
    let query = format!(
        "SELECT name, type FROM pragma_table_info('{}') ORDER BY cid",
        table.name
    );
    let fields = sqlx::query_as::<_, (String, String)>(&query)
        .fetch_all(tx)
        .await?;
    fields
        .into_iter()
        .map(|(name, sql_type)| {
            let kind = match sql_type.as_str() {
                "INTEGER" if table.booleans.contains(&name.as_str()) => Kind::Boolean,
                "INTEGER" => Kind::Integer,
                "TEXT" => Kind::Text,
                "BLOB" => Kind::Blob,
                _ => {
                    return Err(invalid(format!(
                        "unrecognized SQLite type in {}.{name}",
                        table.name
                    )))
                }
            };
            Ok((name, kind))
        })
        .collect()
}

fn encode_value(row: &SqliteRow, name: &str, kind: Kind) -> ArchiveResult<Value> {
    let value = match kind {
        Kind::Integer => row.try_get::<Option<i64>, _>(name)?.map(Value::from),
        Kind::Boolean => row.try_get::<Option<bool>, _>(name)?.map(Value::from),
        Kind::Text => row.try_get::<Option<String>, _>(name)?.map(Value::from),
        Kind::Blob => row.try_get::<Option<Vec<u8>>, _>(name)?.map(|bytes| {
            let mut buffer = vec![0; bytes.len().div_ceil(3) * 4];
            Value::String(
                Encoding::B64
                    .encode(&bytes, &mut buffer)
                    .expect("base64 buffer is large enough")
                    .to_owned(),
            )
        }),
    };
    Ok(value.unwrap_or(Value::Null))
}

pub(super) async fn clear_demo(tx: &mut SqliteConnection) -> ArchiveResult<()> {
    for table in TABLES.iter().rev() {
        sqlx::query(&format!("DELETE FROM {}", table.name))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

pub(super) async fn ensure_empty(tx: &mut SqliteConnection, hint: &str) -> ArchiveResult<()> {
    for table in TABLES {
        let populated = if table.name == "users" {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM users WHERE NOT (
                    id = ?1 AND email = ?2 AND display_name = ?3 AND color_index = 0
                    AND is_instance_admin = 1 AND oidc_issuer IS NULL AND oidc_subject IS NULL
                    AND avatar_url IS NULL AND password_hash IS NULL AND last_seen_at IS NULL
                ))",
            )
            .bind(DEFAULT_OWNER_ID.to_string())
            .bind(DEFAULT_OWNER_EMAIL)
            .bind(DEFAULT_OWNER_NAME)
            .fetch_one(&mut *tx)
            .await?
        } else {
            sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM {})", table.name))
                .fetch_one(&mut *tx)
                .await?
        };
        if populated {
            return Err(super::populated_target(table.name, hint));
        }
    }
    sqlx::query("DELETE FROM users").execute(tx).await?;
    Ok(())
}

pub(super) async fn restore(
    tx: &mut SqliteConnection,
    table: &Table,
    rows: RestoreRows,
) -> ArchiveResult<()> {
    let columns = columns(tx, table).await?;
    for row in rows {
        let row = row?;
        check_columns(&row, columns.iter().map(|(name, _)| name.as_str()))?;
        let mut query = QueryBuilder::new(format!("INSERT INTO {} (", table.name));
        query.push(
            columns
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
        query.push(") VALUES (");
        let mut values = query.separated(", ");
        for (name, kind) in &columns {
            let value = &row[name];
            match (value, kind) {
                (Value::Null, _) => {
                    values.push("NULL");
                }
                (Value::Number(number), Kind::Integer) => {
                    values.push_bind(number.as_i64().ok_or_else(|| invalid_column(table, name))?);
                }
                (Value::Bool(value), Kind::Boolean) => {
                    values.push_bind(*value);
                }
                (Value::String(text), Kind::Text) => {
                    values.push_bind(text);
                }
                (Value::String(data), Kind::Blob) => {
                    values.push_bind(decode_blob(data)?);
                }
                _ => return Err(invalid_column(table, name)),
            }
        }
        query.push(")");
        query.build().execute(&mut *tx).await?;
    }
    Ok(())
}

fn invalid_column(table: &Table, name: &str) -> Box<dyn std::error::Error + Send + Sync> {
    invalid(format!("invalid value for {}.{name}", table.name))
}
