use std::future::poll_fn;
use std::io::Write;

use serde_json::Value;
use sqlx::PgConnection;

use super::{check_columns, decode_blob, invalid, RestoreRows, RowData, Table, TABLES};
use crate::auth::tokens::hex_encode;
use crate::cli::ArchiveResult;
use crate::store::{DEFAULT_OWNER_EMAIL, DEFAULT_OWNER_ID, DEFAULT_OWNER_NAME};

pub(super) async fn dump(
    tx: &mut PgConnection,
    table: &Table,
    out: &mut impl Write,
) -> ArchiveResult<u64> {
    let mut projection = "to_jsonb(t)".to_owned();
    if table.name == "docs" {
        projection.push_str(" - 'search_tsv'");
    }
    for blob in table.blobs {
        projection.push_str(&format!(
            " || jsonb_build_object('{blob}', translate(encode(t.{blob}, 'base64'), E'\\n=', ''))"
        ));
    }
    let timestamps: Vec<(String, String)> = sqlx::query_as(
        "SELECT attname, quote_ident(attname) FROM pg_attribute
         WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped
           AND atttypid = 'timestamptz'::regtype",
    )
    .bind(table.name)
    .fetch_all(&mut *tx)
    .await?;
    for (name, column) in timestamps {
        projection.push_str(&format!(
            r#" || jsonb_build_object('{}',
              to_char(t.{column} AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'))"#,
            name.replace('\'', "''"),
        ));
    }
    let query = format!(
        "SELECT {projection} FROM {} t ORDER BY {}",
        table.name, table.key
    );
    let mut rows = sqlx::query_scalar::<_, sqlx::types::Json<RowData>>(&query).fetch(tx);
    let mut count = 0;
    while let Some(sqlx::types::Json(mut data)) = poll_fn(|cx| rows.as_mut().poll_next(cx))
        .await
        .transpose()?
    {
        for &field in table.json_text {
            let value = data
                .get_mut(field)
                .ok_or_else(|| invalid(format!("missing column {field}")))?;
            if !value.is_null() {
                *value = Value::String(value.to_string());
            }
        }
        serde_json::to_writer(&mut *out, &data)?;
        out.write_all(b"\n")?;
        count += 1;
    }
    Ok(count)
}

pub(super) async fn clear_demo(tx: &mut PgConnection) -> ArchiveResult<()> {
    // TRUNCATE releases relation files at commit, so reset also restores the byte budget.
    let tables = TABLES
        .iter()
        .map(|table| table.name)
        .collect::<Vec<_>>()
        .join(", ");
    sqlx::query(&format!("TRUNCATE {tables}"))
        .execute(tx)
        .await?;
    Ok(())
}

pub(super) async fn ensure_empty(tx: &mut PgConnection, hint: &str) -> ArchiveResult<()> {
    let tables = TABLES.iter().map(|t| t.name).collect::<Vec<_>>().join(", ");
    sqlx::query(&format!("LOCK TABLE {tables} IN SHARE ROW EXCLUSIVE MODE"))
        .execute(&mut *tx)
        .await?;
    for table in TABLES {
        let populated = if table.name == "users" {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM users WHERE NOT (
                    id = $1 AND email = $2 AND display_name = $3 AND color_index = 0
                    AND is_instance_admin AND oidc_issuer IS NULL AND oidc_subject IS NULL
                    AND avatar_url IS NULL AND password_hash IS NULL AND last_seen_at IS NULL
                ))",
            )
            .bind(DEFAULT_OWNER_ID)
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
    tx: &mut PgConnection,
    table: &Table,
    rows: RestoreRows,
) -> ArchiveResult<()> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname FROM pg_attribute
         WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped AND attgenerated = ''
         ORDER BY attnum",
    )
    .bind(table.name)
    .fetch_all(&mut *tx)
    .await?;
    let names = columns
        .iter()
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "INSERT INTO {table} ({names}) OVERRIDING SYSTEM VALUE
         SELECT {names} FROM jsonb_populate_record(NULL::{table}, $1)",
        table = table.name,
    );
    for row in rows {
        let mut row = row?;
        check_columns(&row, columns.iter().map(String::as_str))?;
        for &field in table.blobs {
            if let Some(value) = row.get_mut(field).filter(|value| !value.is_null()) {
                let encoded = value
                    .as_str()
                    .ok_or_else(|| invalid(format!("invalid base64 in {field}")))?;
                *value = Value::String(format!("\\x{}", hex_encode(&decode_blob(encoded)?)));
            }
        }
        for &field in table.json_text {
            if let Some(value) = row.get_mut(field).filter(|value| !value.is_null()) {
                let encoded = value
                    .as_str()
                    .ok_or_else(|| invalid(format!("invalid JSON text in {field}")))?;
                *value = serde_json::from_str(encoded)?;
            }
        }
        sqlx::query(&query)
            .bind(sqlx::types::Json(row))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

pub(super) async fn restart_sequences(tx: &mut PgConnection) -> ArchiveResult<()> {
    let next_audit: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) + 1 FROM audit_logs")
        .fetch_one(&mut *tx)
        .await?;
    let next_update: i64 = sqlx::query_scalar(
        "SELECT GREATEST((SELECT MAX(seq) FROM doc_updates), (SELECT MAX(last_seq) FROM doc_snapshots), 0) + 1"
    ).fetch_one(&mut *tx).await?;
    sqlx::query(&format!(
        "ALTER TABLE audit_logs ALTER COLUMN id RESTART WITH {next_audit}"
    ))
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        "ALTER TABLE doc_updates ALTER COLUMN seq RESTART WITH {next_update}"
    ))
    .execute(tx)
    .await?;
    Ok(())
}
