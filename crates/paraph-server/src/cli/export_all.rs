use std::path::Path;

use serde_json::{json, Value};
use uuid::Uuid;

use super::{ArchiveResult, TarWriter};
use crate::export::{bundle_documents, persisted_doc, safe_filename};
use crate::store::NewAuditLog;
use crate::DbStore;

pub(super) async fn write(store: &DbStore, data_dir: &Path, output: &Path) -> ArchiveResult<u64> {
    let mut tar = TarWriter::new(output)?;
    let mut after = None;
    let mut count = 0;
    loop {
        let ids = active_doc_ids(store, after).await?;
        if ids.is_empty() {
            break;
        }
        for id in ids {
            after = Some(id);
            let Some(doc) = store
                .get_doc_by_id(id)
                .await?
                .filter(|doc| doc.trashed_at.is_none())
            else {
                continue;
            };
            let folder = format!("{}-{}", safe_filename(&doc.slug), id);
            let document = persisted_doc(store, id).await?;
            let threads = store.list_comments(id, None).await?.comments;
            for (name, data) in bundle_documents(&document, &threads)? {
                tar.append_bytes(&format!("{folder}/{name}"), &data)?;
            }
            tar.append_bytes(
                &format!("{folder}/threads.json"),
                &serde_json::to_vec(&threads)?,
            )?;
            tar.append_bytes(
                &format!("{folder}/metadata.json"),
                &serde_json::to_vec(&doc)?,
            )?;
            let (versions, approvals) = review_metadata(store, id).await?;
            tar.append_bytes(
                &format!("{folder}/versions.json"),
                &serde_json::to_vec(&versions)?,
            )?;
            tar.append_bytes(
                &format!("{folder}/approvals.json"),
                &serde_json::to_vec(&approvals)?,
            )?;
            for attachment in store.list_attachments(id, i64::MAX).await? {
                let name = format!(
                    "{folder}/attachments/{}-{}",
                    attachment.id.0,
                    safe_filename(&attachment.original_filename)
                );
                tar.append_bytes(&name, &attachment.read(data_dir)?)?;
            }
            count += 1;
        }
    }
    tar.finish()?;
    store
        .insert_audit_log(NewAuditLog {
            actor_token_id: None,
            actor_user_id: None,
            actor_link_id: None,
            actor_anon_id: None,
            ip_addr: None,
            user_agent: None,
            doc_id: None,
            action: "export.all".into(),
            metadata: json!({ "documentCount": count }),
        })
        .await?;
    Ok(count)
}

async fn active_doc_ids(store: &DbStore, after: Option<Uuid>) -> ArchiveResult<Vec<Uuid>> {
    let ids = match store {
        DbStore::Sqlite(store) => sqlx::query_scalar::<_, sqlx::types::Text<Uuid>>(
            "SELECT id FROM docs WHERE trashed_at IS NULL AND (?1 IS NULL OR id > ?1)
                 ORDER BY id LIMIT 100",
        )
        .bind(after.map(|id| id.to_string()))
        .fetch_all(&store.read_pool)
        .await?
        .into_iter()
        .map(|id| id.0)
        .collect(),
        DbStore::Postgres(store) => {
            sqlx::query_scalar(
                "SELECT id FROM docs WHERE trashed_at IS NULL AND ($1::uuid IS NULL OR id > $1)
                 ORDER BY id LIMIT 100",
            )
            .bind(after)
            .fetch_all(&store.pool)
            .await?
        }
    };
    Ok(ids)
}

type ReviewRows = Vec<sqlx::types::Json<Value>>;

async fn review_metadata(store: &DbStore, id: Uuid) -> ArchiveResult<(ReviewRows, ReviewRows)> {
    let (versions, approvals) = match store {
        DbStore::Sqlite(store) => {
            let id = id.to_string();
            let versions = sqlx::query_scalar(
                "SELECT json_object('id', id, 'doc_id', doc_id, 'version_num', version_num,
                    'label', label, 'kind', kind, 'snapshot_epoch', snapshot_epoch,
                    'frontiers_hash', lower(hex(frontiers_hash)), 'authors_summary', json(authors_summary),
                    'created_by', created_by, 'created_by_token_id', created_by_token_id, 'created_by_agent_name', created_by_agent_name, 'created_at', created_at)
                 FROM doc_versions WHERE doc_id = ?1 ORDER BY version_num",
            ).bind(&id).fetch_all(&store.read_pool).await?;
            let approvals = sqlx::query_scalar(
                "SELECT json_object('id', id, 'doc_id', doc_id, 'reviewer_id', reviewer_id,
                    'requested_by', requested_by, 'status', status, 'version_id', version_id,
                    'frontiers_hash', CASE WHEN frontiers_hash IS NOT NULL THEN lower(hex(frontiers_hash)) END,
                    'decided_by_token_id', decided_by_token_id, 'decided_by_agent_name', decided_by_agent_name, 'note', note, 'requested_at', requested_at, 'decided_at', decided_at)
                 FROM doc_approvals WHERE doc_id = ?1 ORDER BY id",
            ).bind(&id).fetch_all(&store.read_pool).await?;
            (versions, approvals)
        }
        DbStore::Postgres(store) => {
            let versions = sqlx::query_scalar(
                "SELECT to_jsonb(v) - ARRAY['version_vector', 'frontiers', 'pm_json_zstd', 'content_md_zstd']
                    || jsonb_build_object('frontiers_hash', encode(frontiers_hash, 'hex'))
                 FROM doc_versions v WHERE doc_id = $1 ORDER BY version_num",
            ).bind(id).fetch_all(&store.pool).await?;
            let approvals = sqlx::query_scalar(
                "SELECT to_jsonb(a) || jsonb_build_object('frontiers_hash', encode(frontiers_hash, 'hex'))
                 FROM doc_approvals a WHERE doc_id = $1 ORDER BY id",
            ).bind(id).fetch_all(&store.pool).await?;
            (versions, approvals)
        }
    };
    Ok((versions, approvals))
}
