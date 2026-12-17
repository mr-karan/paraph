mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use argon2::password_hash::Encoding;
use loro::cursor::Side;
use loro::{Container, ContainerTrait, ExportMode, LoroDoc, LoroText, ValueOrContainer};
use paraph_core::{
    build_suggest_text_edit, project_markdown, MarkdownExportMode, Role, SuggestCoalesceContext,
    VerifiedActor,
};
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::tokens::{generate_cap_grant_token, generate_session_token, sha256_bytes};
use paraph_server::rooms::protocol::{encode_sync_update, MSG_SYNC, SYNC_UPDATE};
use paraph_server::store::{
    AuditLogQuery, CreateDocInput, CreateShareLinkInput, DocListQuery, NewAuditLog,
    PendingWalUpdate,
};
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Connection;
use time::{Duration, OffsetDateTime};
use tokio::net::TcpListener;
use uuid::Uuid;

use support::{
    handshake_ws_auth, http_req, http_req_bytes, CookieJar, EphemeralPostgres, EphemeralSqlite,
    HttpResp, TempDir,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
const BASELINE: &str = "A portable aardvark";
const SUGGESTION: &str = " in review";

#[tokio::test]
async fn sqlite_wal_attachments_export_backup() {
    let source = EphemeralSqlite::create();
    let target = EphemeralSqlite::create();
    let portable = EphemeralPostgres::start();
    exercise(source.url(), target.url(), portable.url()).await;
}

#[tokio::test]
async fn postgres_attachments_export_backup() {
    let source = EphemeralPostgres::start();
    let target = EphemeralPostgres::start();
    let portable = EphemeralSqlite::create();
    exercise(source.url(), target.url(), portable.url()).await;
}

async fn exercise(source_url: &str, target_url: &str, portable_url: &str) {
    let temp = TempDir::new("wave1c");
    let source = Settings::new(&temp.path, "source", source_url);
    let target = Settings::new(&temp.path, "target", target_url);
    let store = DbStore::connect(source_url).await.unwrap();
    if source_url.starts_with("sqlite:") {
        let mut conn = sqlx::SqliteConnection::connect(source_url).await.unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
    }
    let owner = user(&store, "owner").await;
    let viewer = user(&store, "viewer").await;
    let outsider = user(&store, "outsider").await;
    let doc = store
        .create_doc(CreateDocInput {
            team_id: None,
            title: Some("Portable aardvark".into()),
            tags: vec!["review".into()],
            slug: Some("portable".into()),
            owner_id: Some(owner),
            folder_id: None,
        })
        .await
        .unwrap();
    let second = store
        .create_doc(CreateDocInput {
            title: Some("Second doc".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let trash = store
        .create_doc(CreateDocInput {
            title: Some("Trashed doc".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    store.trash_doc(trash.id).await.unwrap();

    store
        .upsert_doc_member(doc.id, viewer, Role::View, owner)
        .await
        .unwrap();
    let link = store
        .create_share_link(CreateShareLinkInput {
            doc_id: doc.id,
            label: "Guest reader".into(),
            token_hash: sha256_bytes("fixture"),
            role: Role::View,
            require_login: false,
            password_hash: None,
            expires_at: None,
            max_uses: Some(10),
            created_by: owner,
        })
        .await
        .unwrap();
    let capability = generate_cap_grant_token();
    store
        .redeem_share_link_and_mint_grant(link.id, &sha256_bytes(&capability), "guest", 1)
        .await
        .unwrap()
        .unwrap();

    let mut config = Config::load(Some(&source.config)).unwrap();
    config.storage.max_attachment_bytes = 64;
    config.crdt.wal_flush_ms = 60_000;
    let cookies = CookiePolicy::from_public_url(&config.app.public_url);
    let owner_jar = session(&store, cookies, owner).await;
    let viewer_jar = session(&store, cookies, viewer).await;
    let outsider_jar = session(&store, cookies, outsider).await;
    let mut guest_jar = CookieJar::default();
    guest_jar.absorb_set_cookies(&[format!("{}={capability}", cookies.cap_cookie_name(doc.id))]);

    let (app, hub) = build_app(config, store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let token=http_req(addr,"POST","/api/v1/tokens",Some(&mut owner_jar.clone()),Some(&json!({"name":"portable token","roleCeiling":"suggest","scopeType":"doc","scopeDocId":doc.id,"expiresInDays":30}))).await;
    assert_status(&token, 201);
    let doc_path = format!("/api/v1/docs/{}", doc.id);
    let comments = format!("{doc_path}/comments");
    let created = http_req(
        addr,
        "POST",
        &comments,
        Some(&mut owner_jar.clone()),
        Some(&json!({
            "bodyMd": format!("Please review @[viewer](user:{viewer})"),
        })),
    )
    .await;
    assert_status(&created, 201);
    let comment = created.json()["data"]["comment"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_status(
        &http_req(
            addr,
            "POST",
            &format!("{comments}/{comment}/messages"),
            Some(&mut owner_jar.clone()),
            Some(&json!({"bodyMd": "Follow-up"})),
        )
        .await,
        201,
    );

    let upload_path = format!("{doc_path}/attachments");
    let upload = |bytes, jar: &CookieJar| {
        let mut jar = jar.clone();
        let path = upload_path.as_str();
        async move {
            http_req_bytes(
                addr,
                "POST",
                path,
                Some(&mut jar),
                bytes,
                &[
                    ("Content-Type", "image/png"),
                    ("X-Filename", "../review picture.png"),
                ],
            )
            .await
        }
    };
    let unsupported = http_req_bytes(
        addr,
        "POST",
        &upload_path,
        Some(&mut owner_jar.clone()),
        b"GIF89a fixture",
        &[("Content-Type", "text/plain")],
    )
    .await;
    assert_status(&unsupported, 415);
    assert_eq!(
        unsupported.json()["error"]["code"],
        "UNSUPPORTED_MEDIA_TYPE"
    );

    for payload in [
        b"<svg></svg>".as_slice(),
        b"<!doctype html><script></script>",
    ] {
        let response = upload(payload, &owner_jar).await;
        assert_status(&response, 400);
        assert_eq!(response.json()["error"]["code"], "UNSUPPORTED_MEDIA_TYPE");
    }
    assert_status(&upload(&[0; 65], &owner_jar).await, 413);
    assert_status(&upload(PNG, &viewer_jar).await, 403);
    if source_url.starts_with("sqlite:") {
        let mut conn = sqlx::SqliteConnection::connect(source_url).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER test_reject_attachment BEFORE INSERT ON attachments
             BEGIN SELECT RAISE(ABORT, 'test insert failure'); END",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let failed = upload(PNG, &owner_jar).await;
        assert_status(&failed, 500);
        let hash = format!("{:x}", Sha256::digest(PNG));
        assert!(!source
            .data
            .join("attachments")
            .join(&hash[..2])
            .join(hash)
            .exists());
        sqlx::query("DROP TRIGGER test_reject_attachment")
            .execute(&mut conn)
            .await
            .unwrap();
    }
    let uploaded = upload(PNG, &owner_jar).await;
    assert_status(&uploaded, 201);
    let uploaded = uploaded.json();
    let attachment_url = uploaded["url"].as_str().unwrap();
    let attachment_id = uploaded["id"].as_str().unwrap();
    let hash = uploaded["sha256Hex"].as_str().unwrap();
    let blob = format!("attachments/{}/{hash}", &hash[..2]);
    assert_eq!(uploaded["mimeType"], "image/png");
    assert_eq!(uploaded["originalFilename"], "../review picture.png");
    assert_eq!(uploaded["byteSize"], PNG.len());
    assert_eq!(fs::read(source.data.join(&blob)).unwrap(), PNG);
    assert_status(
        &http_req(addr, "GET", attachment_url, None, None).await,
        401,
    );
    assert_status(
        &http_req(
            addr,
            "GET",
            attachment_url,
            Some(&mut outsider_jar.clone()),
            None,
        )
        .await,
        403,
    );
    assert_status(
        &http_req(
            addr,
            "GET",
            &format!("/api/v1/attachments/{}", Uuid::nil()),
            Some(&mut viewer_jar.clone()),
            None,
        )
        .await,
        404,
    );
    for mut jar in [viewer_jar.clone(), guest_jar.clone()] {
        let downloaded = http_req(addr, "GET", attachment_url, Some(&mut jar), None).await;
        assert_status(&downloaded, 200);
        assert_eq!(downloaded.as_ref(), PNG);
        assert_eq!(downloaded.header("content-type"), Some("image/png"));
        assert_eq!(
            downloaded.header("content-security-policy"),
            Some("sandbox")
        );
        assert_eq!(downloaded.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(
            downloaded.header("cache-control"),
            Some("private, max-age=31536000, immutable")
        );
    }
    let audit = store
        .list_audit_logs(&AuditLogQuery {
            actor_user_id: None,
            doc_id: Some(doc.id),
            action: Some("attachment.uploaded".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.items.len(), 1);
    assert_eq!(audit.items[0].actor_user_id, Some(owner));

    let (mut editor, access, live) = handshake_ws_auth(addr, &doc.id.to_string(), &owner_jar).await;
    let (mut reader, _, _) = handshake_ws_auth(addr, &doc.id.to_string(), &viewer_jar).await;
    let vv = live.oplog_vv();
    let text = first_text(&live);
    text.insert(0, BASELINE).unwrap();
    live.commit();
    let delta = live.export(ExportMode::updates(&vv)).unwrap();
    editor
        .send_binary(&encode_sync_update(access.snapshot_epoch, &delta))
        .await;
    expect_update(&mut reader, &delta).await;
    let encode_cursor = |index, side| {
        let bytes = text.get_cursor(index, side).unwrap().encode();
        let mut buffer = vec![0; Encoding::B64.encoded_len(&bytes)];
        Encoding::B64
            .encode(&bytes, &mut buffer)
            .unwrap()
            .to_owned()
    };
    assert_status(
        &http_req(
            addr,
            "PATCH",
            &format!("{comments}/{comment}/anchor"),
            Some(&mut owner_jar.clone()),
            Some(&json!({
                "anchorOrphaned": false,
                "startCursor": encode_cursor(2, Side::Right),
                "endCursor": encode_cursor(9, Side::Left),
            })),
        )
        .await,
        200,
    );
    let draft = build_suggest_text_edit(
        &live,
        &text.id(),
        BASELINE.len()..BASELINE.len(),
        SUGGESTION,
        &VerifiedActor {
            actor_key: access.actor_key,
            display_name: access.display_name,
            role: Role::Owner,
        },
        "suggestion_fixture",
        &SuggestCoalesceContext::fresh(1000),
    )
    .unwrap();
    editor
        .send_binary(&encode_sync_update(
            access.snapshot_epoch,
            &draft.update_bytes,
        ))
        .await;
    expect_update(&mut reader, &draft.update_bytes).await;
    assert_eq!(
        store.count_doc_updates(doc.id).await.unwrap(),
        0,
        "exports must see edits before WAL flush"
    );

    let export = format!("{doc_path}/export");
    let baseline = http_req(addr, "GET", &export, Some(&mut viewer_jar.clone()), None).await;
    assert_status(&baseline, 200);
    assert_eq!(
        baseline.header("content-disposition"),
        Some("attachment; filename=\"portable.md\"")
    );
    assert_eq!(baseline.text().trim(), BASELINE);
    let critic = http_req(
        addr,
        "GET",
        &format!("{export}?format=critic"),
        Some(&mut guest_jar),
        None,
    )
    .await;
    assert_status(&critic, 200);
    assert!(
        critic.text().contains("{++ in review++}"),
        "{}",
        critic.text()
    );
    assert!(critic.text().contains("{==portable==}{>>"));
    let zip = http_req(
        addr,
        "GET",
        &format!("{export}?format=zip"),
        Some(&mut viewer_jar.clone()),
        None,
    )
    .await;
    assert_status(&zip, 200);
    assert_eq!(
        zip.header("content-length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        zip.as_ref().len()
    );
    let exported = store
        .list_audit_logs(&AuditLogQuery {
            actor_user_id: None,
            doc_id: Some(doc.id),
            action: Some("doc.exported".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(exported.items.len(), 3);
    assert!(exported
        .items
        .iter()
        .any(|entry| entry.metadata["format"] == "zip"));
    let entries = read_zip(zip.as_ref());
    let attachment = format!("attachments/{attachment_id}-review_picture.png");
    assert_eq!(entries.len(), 5);
    assert_eq!(entries["document.md"], baseline.as_ref());
    assert_eq!(entries["document.critic.md"], critic.as_ref());
    assert_eq!(entries[&attachment], PNG);
    let threads: Value = serde_json::from_slice(&entries["threads.json"]).unwrap();
    assert_eq!(threads[0]["id"], comment);
    assert_eq!(threads[0]["messages"][1]["bodyMd"], "Follow-up");
    let snapshot = LoroDoc::new();
    snapshot.import(&entries["document.loro"]).unwrap();
    assert_eq!(
        project_markdown(&snapshot, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown
            .trim(),
        BASELINE
    );

    editor.send_close().await;
    reader.send_close().await;
    hub.shutdown_all().await.unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());

    let state = store.load_room_state(doc.id).await.unwrap();
    let persisted = LoroDoc::new();
    persisted.import(&state.snapshot_blob).unwrap();
    let vv = persisted.oplog_vv();
    first_text(&persisted).insert(0, "Updated: ").unwrap();
    persisted.commit();
    let tail = persisted.export(ExportMode::updates(&vv)).unwrap();
    store
        .append_updates(
            doc.id,
            state.snapshot_epoch,
            &[PendingWalUpdate {
                actor_name: None,
                actor_user_id: Some(owner),
                actor_link_id: None,
                actor_key: format!("user:{owner}"),
                update_blob: tail.clone(),
            }],
            Some("Updated: A portable aardvark"),
            None,
        )
        .await
        .unwrap();

    let version = Uuid::now_v7();
    let approval = Uuid::now_v7();
    seed_review_metadata(source_url, doc.id, version, approval, owner, viewer).await;
    if source_url.starts_with("postgres:") {
        let mut conn = sqlx::PgConnection::connect(source_url).await.unwrap();
        sqlx::query(
            "UPDATE sessions SET
            created_at = TIMESTAMPTZ '2026-06-01 12:00:00.123456+05:30',
            expires_at = TIMESTAMPTZ '2040-06-01 12:00:00.987654+05:30'",
        )
        .execute(&mut conn)
        .await
        .unwrap();
    }

    let export_all = temp.path.join("all.tar.zst");
    assert!(source
        .run("export-all", "--out", &export_all, &[])
        .contains("2 documents"));
    let takeout = read_tar(&export_all);
    let prefix = format!("portable-{}", doc.id);
    assert_eq!(takeout.len(), 15);
    assert_eq!(
        takeout[&format!("{prefix}/document.critic.md")],
        [b"Updated: ".as_slice(), critic.as_ref()].concat()
    );
    let exported_threads: Value =
        serde_json::from_slice(&takeout[&format!("{prefix}/threads.json")]).unwrap();
    assert_eq!(exported_threads, threads);
    let versions: Value =
        serde_json::from_slice(&takeout[&format!("{prefix}/versions.json")]).unwrap();
    let versions = versions.as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["kind"], "auto");
    assert_eq!(versions[1]["id"], version.to_string());
    assert_eq!(versions[1]["label"], "First review");
    assert_eq!(versions[1]["authors_summary"], json!([]));
    assert!(versions
        .iter()
        .all(|version| version.get("pm_json_zstd").is_none()));
    let approvals: Value =
        serde_json::from_slice(&takeout[&format!("{prefix}/approvals.json")]).unwrap();
    assert_eq!(approvals[0]["id"], approval.to_string());
    assert_eq!(approvals[0]["version_id"], version.to_string());
    assert_eq!(approvals[0]["status"], "approved");
    assert_eq!(approvals[0]["frontiers_hash"], "aa");
    let audit = store
        .list_audit_logs(&AuditLogQuery {
            action: Some("export.all".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.items.len(), 1);
    assert_eq!(audit.items[0].metadata, json!({"documentCount": 2}));
    assert_eq!(
        takeout[&format!("{prefix}/document.md")],
        b"Updated: A portable aardvark"
    );
    assert_eq!(takeout[&format!("{prefix}/{attachment}")], PNG);
    assert!(takeout.contains_key(&format!("{}-{}/document.md", second.slug, second.id)));
    assert!(!takeout
        .keys()
        .any(|path| path.contains(&trash.id.to_string())));

    // The review server is stopped by now, so file the document through a fresh one.
    let (app, hub) = build_app(Config::load(Some(&source.config)).unwrap(), store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let folder = |body: Value| {
        let mut jar = owner_jar.clone();
        async move {
            let created =
                http_req(addr, "POST", "/api/v1/folders", Some(&mut jar), Some(&body)).await;
            assert_status(&created, 201);
            created.json()["data"]["id"].as_str().unwrap().to_owned()
        }
    };
    let parent = folder(json!({"name":"Specs"})).await;
    let child = folder(json!({"name":"Drafts","parentId":parent})).await;
    assert_status(
        &http_req(
            addr,
            "PATCH",
            &doc_path,
            Some(&mut owner_jar.clone()),
            Some(&json!({"folderId": child})),
        )
        .await,
        200,
    );
    let linker = http_req(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&mut owner_jar.clone()),
        Some(&json!({"title":"Index","markdown":"See [[portable]]."})),
    )
    .await;
    assert_status(&linker, 201);
    server.abort();
    hub.shutdown_all().await.unwrap();

    let backup = temp.path.join("backup.tar.zst");
    assert!(source
        .run("backup", "--out", &backup, &[])
        .contains("4 documents"));
    let original = fs::read(&backup).unwrap();
    assert_failed(
        &source.invoke("backup", "--out", &backup, &[]),
        "choose an unused --out path",
    );
    assert_eq!(fs::read(&backup).unwrap(), original);
    let members = read_tar(&backup);
    let manifest: Value = serde_json::from_slice(&members["manifest.json"]).unwrap();
    assert_eq!(manifest["format_version"], 7);
    let folder_rows: Vec<Value> = members["tables/folders.ndjson"]
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(folder_rows.len(), 2);
    assert!(
        folder_rows[0]["parent_id"].is_null(),
        "parents precede children"
    );
    assert_eq!(folder_rows[1]["parent_id"], folder_rows[0]["id"]);
    for (name, count) in [
        ("folders", 2),
        ("doc_links", 1),
        ("templates", 1),
        ("api_tokens", 1),
        ("webhooks", 1),
        ("users", 4),
        ("sessions", 3),
        ("docs", 4),
        ("share_links", 1),
        ("share_link_grants", 1),
        ("doc_snapshots", 4),
        ("doc_updates", 1),
        ("comments", 1),
        ("comment_messages", 2),
        ("attachments", 1),
        ("doc_versions", 2),
        ("doc_approvals", 1),
    ] {
        assert_eq!(
            manifest["row_counts"][name], count,
            "backup row count for {name}"
        );
    }
    assert!(manifest["row_counts"]["notifications"].as_u64().unwrap() >= 1);
    assert!(manifest["row_counts"]["audit_logs"].as_u64().unwrap() >= 4);
    assert_eq!(members[&format!("attachments/{hash}")], PNG);

    let confirmation = ["--confirm-empty-target"];
    let refused = target.invoke("restore", "--in", &backup, &[]);
    assert_failed(&refused, "requires --confirm-empty-target");
    let corrupted = temp.path.join("corrupted.tar.zst");
    let mut damaged = members.clone();
    damaged.insert("tables/users.ndjson".into(), b"corrupt".to_vec());
    write_tar(&corrupted, &damaged);
    let refused = target.invoke("restore", "--in", &corrupted, &confirmation);
    assert_failed(&refused, "SHA-256 checksums differ");
    assert!(!target.data.exists());
    target.run("restore", "--in", &backup, &confirmation);
    assert_eq!(fs::read(target.data.join(&blob)).unwrap(), PNG);
    let refused = target.invoke("restore", "--in", &backup, &confirmation);
    assert_failed(&refused, "target database contains data");

    let roundtrip = temp.path.join("restored.tar.zst");
    target.run("backup", "--out", &roundtrip, &[]);
    assert!(
        fs::read(&backup).unwrap() == fs::read(roundtrip).unwrap(),
        "same-backend backups must be byte-identical"
    );
    verify_restored(target_url, doc.id, &tail).await;
    verify_folders(target_url, doc.id, &child).await;

    let portable = Settings::new(&temp.path, "portable", portable_url);
    portable.run("restore", "--in", &backup, &confirmation);
    assert_eq!(fs::read(portable.data.join(&blob)).unwrap(), PNG);
    if portable_url.starts_with("sqlite:") {
        let mut conn = sqlx::SqliteConnection::connect(portable_url).await.unwrap();
        let times: Vec<(String, String)> =
            sqlx::query_as("SELECT created_at, expires_at FROM sessions")
                .fetch_all(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            times,
            vec![
                (
                    "2026-06-01T06:30:00.123Z".into(),
                    "2040-06-01T06:30:00.987Z".into()
                );
                3
            ]
        );
    }
    verify_restored(portable_url, doc.id, &tail).await;
    verify_folders(portable_url, doc.id, &child).await;
}

async fn verify_folders(url: &str, doc_id: Uuid, child: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let doc = store.get_doc_by_id(doc_id).await.unwrap().unwrap();
    assert_eq!(
        doc.folder_id.map(|id| id.to_string()).as_deref(),
        Some(child)
    );
    assert_eq!(index_counts(url).await, (2, 1));
}

/// Folder and document-link row counts.
async fn index_counts(url: &str) -> (i64, i64) {
    let query = "SELECT (SELECT COUNT(*) FROM folders), (SELECT COUNT(*) FROM doc_links)";
    if url.starts_with("sqlite:") {
        let mut conn = sqlx::SqliteConnection::connect(url).await.unwrap();
        sqlx::query_as(query).fetch_one(&mut conn).await.unwrap()
    } else {
        let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
        sqlx::query_as(query).fetch_one(&mut conn).await.unwrap()
    }
}

async fn seed_review_metadata(
    url: &str,
    doc: Uuid,
    version: Uuid,
    approval: Uuid,
    owner: Uuid,
    viewer: Uuid,
) {
    let version_insert = "INSERT INTO doc_versions
        (id, doc_id, version_num, label, kind, snapshot_epoch, version_vector, frontiers,
         frontiers_hash, pm_json_zstd, content_md_zstd, created_by)";
    let template = "INSERT INTO templates(id,name,body_md,created_at,updated_at) VALUES ($1,'Design review','# Context','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')";
    let hook="INSERT INTO webhooks(id,name,url,format,events,secret,enabled,created_at,updated_at) VALUES($1,'portable','https://example.org','generic','[]','fixture',false,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)";
    let approval_insert = "INSERT INTO doc_approvals
        (id, doc_id, reviewer_id, requested_by, status, version_id, frontiers_hash)";
    if url.starts_with("sqlite:") {
        let mut conn = sqlx::SqliteConnection::connect(url).await.unwrap();
        sqlx::query(template)
            .bind(Uuid::now_v7().to_string())
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(hook)
            .bind(Uuid::now_v7().to_string())
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(&format!("{version_insert} VALUES (?1, ?2, (SELECT COALESCE(MAX(version_num), 0) + 1 FROM doc_versions WHERE doc_id = ?2), 'First review', 'manual', 0, X'', X'', X'aa', X'', X'', ?3)"))
            .bind(version.to_string()).bind(doc.to_string()).bind(owner.to_string())
            .execute(&mut conn).await.unwrap();
        sqlx::query(&format!(
            "{approval_insert} VALUES (?1, ?2, ?3, ?4, 'approved', ?5, X'aa')"
        ))
        .bind(approval.to_string())
        .bind(doc.to_string())
        .bind(viewer.to_string())
        .bind(owner.to_string())
        .bind(version.to_string())
        .execute(&mut conn)
        .await
        .unwrap();
    } else {
        let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
        sqlx::query(template)
            .bind(Uuid::now_v7())
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(hook)
            .bind(Uuid::now_v7())
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(&format!("{version_insert} VALUES ($1, $2, (SELECT COALESCE(MAX(version_num), 0) + 1 FROM doc_versions WHERE doc_id = $2), 'First review', 'manual', 0, '', '', decode('aa', 'hex'), '', '', $3)"))
            .bind(version).bind(doc).bind(owner)
            .execute(&mut conn).await.unwrap();
        sqlx::query(&format!(
            "{approval_insert} VALUES ($1, $2, $3, $4, 'approved', $5, decode('aa', 'hex'))"
        ))
        .bind(approval)
        .bind(doc)
        .bind(viewer)
        .bind(owner)
        .bind(version)
        .execute(&mut conn)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn zip_rejects_a_bundle_over_the_size_cap() {
    let db = EphemeralSqlite::create();
    let temp = TempDir::new("zip-limit");
    let settings = Settings::new(&temp.path, "source", db.url());
    let mut config = Config::load(Some(&settings.config)).unwrap();
    config.auth.dev_open_access = true;
    let store = DbStore::connect(db.url()).await.unwrap();
    let doc = store.create_doc(CreateDocInput::default()).await.unwrap();

    let mut image = vec![0; config.storage.max_attachment_bytes];
    image[..PNG.len()].copy_from_slice(PNG);
    let hash = format!("{:x}", Sha256::digest(&image));
    let shard = settings.data.join("attachments").join(&hash[..2]);
    fs::create_dir_all(&shard).unwrap();
    fs::write(shard.join(&hash), &image).unwrap();
    let mut conn = sqlx::SqliteConnection::connect(db.url()).await.unwrap();
    for i in 0..13 {
        sqlx::query(
            "INSERT INTO attachments
                     (id, doc_id, sha256_hex, mime_type, byte_size, original_filename)
                     VALUES (?1, ?2, ?3, 'image/png', ?4, ?5)",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(doc.id.to_string())
        .bind(&hash)
        .bind(image.len() as i64)
        .bind(format!("page-{i}.png"))
        .execute(&mut conn)
        .await
        .unwrap();
    }

    let (app, hub) = build_app(config, store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let path = format!("/api/v1/docs/{}/export?format=zip", doc.id);
    let response = http_req(addr, "GET", &path, None, None).await;
    hub.shutdown_all().await.unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    assert_status(&response, 413);
    assert_eq!(response.json()["error"]["code"], "ZIP_TOO_LARGE");
}

#[tokio::test]
async fn restores_personal_documents_from_a_v1_archive() {
    restore_legacy(1).await;
}
#[tokio::test]
async fn restores_documents_from_a_v2_archive() {
    restore_legacy(2).await;
}
#[tokio::test]
async fn restores_documents_from_a_v3_archive() {
    restore_legacy(3).await;
}
#[tokio::test]
async fn restores_documents_from_a_v4_archive() {
    restore_legacy(4).await;
}
#[tokio::test]
async fn restores_documents_from_a_v5_archive_and_rebuilds_links() {
    restore_legacy(5).await;
}
async fn restore_legacy(version: u32) {
    let source_db = EphemeralSqlite::create();
    let sqlite = EphemeralSqlite::create();
    let postgres = EphemeralPostgres::start();
    let temp = TempDir::new("legacy-backup");
    let source = Settings::new(&temp.path, "source", source_db.url());

    let store = DbStore::connect(source_db.url()).await.unwrap();
    let doc = store.create_doc(CreateDocInput::default()).await.unwrap();
    linking_doc(&store, &doc.slug).await;
    let archive = temp.path.join("backup.tar.zst");
    source.run("backup", "--out", &archive, &[]);
    let mut members = read_tar(&archive);
    let mut manifest: Value = serde_json::from_slice(&members["manifest.json"]).unwrap();
    manifest["format_version"] = json!(version);
    if version == 5 {
        let mut mislabeled = members.clone();
        mislabeled.insert(
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        );
        let bad = temp.path.join("mislabeled-v5.tar.zst");
        write_tar(&bad, &mislabeled);
        let target = Settings::new(&temp.path, "sqlite", sqlite.url());
        assert_failed(
            &target.invoke("restore", "--in", &bad, &["--confirm-empty-target"]),
            "unexpected folder or document link table",
        );
    }
    let links = members.remove("tables/doc_links.ndjson").unwrap();
    assert_eq!(
        links
            .split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .count(),
        1
    );
    for table in ["doc_links", "folders"] {
        manifest["sha256"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("tables/{table}.ndjson"));
        manifest["row_counts"]
            .as_object_mut()
            .unwrap()
            .remove(table);
    }
    assert!(members.remove("tables/folders.ndjson").unwrap().is_empty());
    if version == 4 {
        let mut mislabeled = members.clone();
        mislabeled.insert(
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        );
        let bad = temp.path.join("mislabeled.tar.zst");
        write_tar(&bad, &mislabeled);
        let target = Settings::new(&temp.path, "sqlite", sqlite.url());
        assert_failed(
            &target.invoke("restore", "--in", &bad, &["--confirm-empty-target"]),
            "unexpected templates table",
        );
    }
    for table in [
        "teams",
        "team_members",
        "doc_team_grants",
        "api_tokens",
        "notifications",
        "webhooks",
        "templates",
    ]
    .into_iter()
    .filter(|t| {
        version == 1
            || (version < 3 && *t == "api_tokens")
            || (version < 4 && matches!(*t, "notifications" | "webhooks"))
            || (version < 5 && *t == "templates")
    }) {
        let file = format!("tables/{table}.ndjson");
        assert!(members.remove(&file).unwrap().is_empty());
        manifest["sha256"].as_object_mut().unwrap().remove(&file);
        manifest["row_counts"]
            .as_object_mut()
            .unwrap()
            .remove(table);
    }
    let file = "tables/docs.ndjson";
    let mut bytes = Vec::new();
    for line in members[file]
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
    {
        let mut row: Value = serde_json::from_slice(line).unwrap();
        let removed: &[&str] = if version == 1 {
            &["team_id", "folder_id"]
        } else {
            &["folder_id"]
        };
        for column in removed {
            assert_eq!(
                row.as_object_mut().unwrap().remove(*column),
                Some(Value::Null)
            );
        }
        bytes.extend(serde_json::to_vec(&row).unwrap());
        bytes.push(b'\n');
    }
    manifest["sha256"][file] = json!(format!("{:x}", Sha256::digest(&bytes)));
    members.insert(file.into(), bytes);
    members.insert(
        "manifest.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    write_tar(&archive, &members);
    for (backend, url) in [("sqlite", sqlite.url()), ("postgres", postgres.url())] {
        let target = Settings::new(&temp.path, backend, url);
        target.run("restore", "--in", &archive, &["--confirm-empty-target"]);
        let restored = DbStore::connect(url).await.unwrap();
        assert!(restored
            .get_doc_by_id(doc.id)
            .await
            .unwrap()
            .unwrap()
            .team_id
            .is_none());
        assert_eq!(
            index_counts(url).await,
            (0, 1),
            "links rebuild from Markdown"
        );
    }
    let mut conn = sqlx::SqliteConnection::connect(sqlite.url()).await.unwrap();
    let teams: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM teams")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(teams, 0);
}

/// Creates a document whose accepted Markdown links to `slug`.
async fn linking_doc(store: &DbStore, slug: &str) {
    let mut config = Config::default();
    config.auth.dev_open_access = true;
    let (app, hub) = build_app(config, store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let created = http_req(
        addr,
        "POST",
        "/api/v1/docs",
        None,
        Some(&json!({"title":"Linker","markdown":format!("[[{slug}]]")})),
    )
    .await;
    assert_status(&created, 201);
    server.abort();
    hub.shutdown_all().await.unwrap();
}

#[test]
fn archive_commands_require_an_existing_sqlite_source() {
    let temp = TempDir::new("archive-source");
    let db = temp.path.join("wrong.db");
    let output = temp.path.join("out.tar.zst");
    for existing in [false, true] {
        if existing {
            fs::write(&db, []).unwrap();
        }
        for action in ["backup", "export-all"] {
            let result = Command::new(env!("CARGO_BIN_EXE_paraph"))
                .current_dir(&temp.path)
                .env("PARAPH__DB__URL", "sqlite://wrong.db?mode=rwc")
                .args([action, "--out"])
                .arg(&output)
                .output()
                .unwrap();
            assert_failed(&result, db.to_str().unwrap());
            assert_failed(
                &result,
                if existing {
                    "Paraph schema"
                } else {
                    "does not exist"
                },
            );
            assert!(!output.exists());
            assert_eq!(db.exists(), existing);
            if existing {
                assert_eq!(db.metadata().unwrap().len(), 0);
            }
        }
    }
}

#[tokio::test]
async fn archive_commands_require_a_postgres_schema() {
    let db = EphemeralPostgres::start();
    let temp = TempDir::new("archive-source");
    let source = Settings::new(&temp.path, "source", db.url());
    let output = temp.path.join("out.tar.zst");
    for action in ["backup", "export-all"] {
        assert_failed(
            &source.invoke(action, "--out", &output, &[]),
            "Paraph schema",
        );
        assert!(!output.exists());
    }
}

#[test]
fn restore_accepts_large_table_headers_within_the_total_budget() {
    // A truncated member tests the header limit without staging a gigabyte in CI.
    let temp = TempDir::new("large-table");
    let target = Settings::new(&temp.path, "target", "sqlite::memory:");
    let archive = temp.path.join("large.tar.zst");
    let mut header = tar::Header::new_gnu();
    header.set_path("tables/audit_logs.ndjson").unwrap();
    header.set_size(1024 * 1024 * 1024 + 1);
    header.set_cksum();
    fs::write(
        &archive,
        zstd::encode_all(header.as_bytes().as_slice(), 1).unwrap(),
    )
    .unwrap();
    let result = target.invoke(
        "restore",
        "--in",
        &archive,
        &[
            "--confirm-empty-target",
            "--max-expanded-bytes",
            "4294967296",
        ],
    );
    assert_failed(&result, "does not match its declared size");
}

#[tokio::test]
async fn backup_rejects_rows_larger_than_restore_accepts() {
    let db = EphemeralSqlite::create();
    DbStore::connect(db.url()).await.unwrap().close().await;
    let mut conn = sqlx::SqliteConnection::connect(db.url()).await.unwrap();
    sqlx::query(
        "INSERT INTO audit_logs(action, user_agent) VALUES ('test', printf('%*s', 67108864, ''))",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let temp = TempDir::new("large-row");
    let source = Settings::new(&temp.path, "source", db.url());
    let output = temp.path.join("out.tar.zst");
    assert_failed(
        &source.invoke("backup", "--out", &output, &[]),
        "backup NDJSON line exceeds 67108864 bytes",
    );
    assert!(!output.exists());
}

#[tokio::test]
async fn restore_checks_archive_limits_before_opening_the_database() {
    let temp = TempDir::new("restore-limits");
    let source = Settings::new(
        &temp.path,
        "source",
        &format!("sqlite://{}/source.db?mode=rwc", temp.path.display()),
    );
    let target = Settings::new(
        &temp.path,
        "target",
        &format!("sqlite://{}/target.db?mode=rwc", temp.path.display()),
    );
    DbStore::connect(&format!("sqlite://{}/source.db", temp.path.display()))
        .await
        .unwrap()
        .close()
        .await;
    let backup = temp.path.join("source.tar.zst");
    source.run("backup", "--out", &backup, &[]);
    let rejected = target.invoke(
        "restore",
        "--in",
        &backup,
        &["--confirm-empty-target", "--max-expanded-bytes", "32"],
    );
    assert_failed(&rejected, "exceeds --max-expanded-bytes");
    assert!(!temp.path.join("target.db").exists());
    assert!(!target.data.exists());

    // A complete JSON row can omit a final newline. Add JSON whitespace to
    // exercise the size boundary without changing the row or its schema.
    let members = read_tar(&backup);
    let padded = temp.path.join("padded.tar.zst");
    write_padded_row_backup(&padded, &members);
    let rejected = target.invoke("restore", "--in", &padded, &["--confirm-empty-target"]);
    assert_failed(&rejected, "backup NDJSON line exceeds 67108864 bytes");
    assert!(!temp.path.join("target.db").exists());
    assert!(!target.data.exists());
}

fn write_padded_row_backup(path: &Path, members: &BTreeMap<String, Vec<u8>>) {
    let member = "tables/users.ndjson";
    let row = members[member].strip_suffix(b"\n").unwrap();
    let limit = 64 * 1024 * 1024 + 1;
    let spaces = limit - row.len();
    let mut digest = Sha256::new();
    digest.update(row);
    let buffer = [b' '; 32 * 1024];
    for chunk in (0..spaces).step_by(buffer.len()) {
        digest.update(&buffer[..(spaces - chunk).min(buffer.len())]);
    }
    let mut manifest: Value = serde_json::from_slice(&members["manifest.json"]).unwrap();
    manifest["sha256"][member] = json!(format!("{:x}", digest.finalize()));
    let manifest = serde_json::to_vec(&manifest).unwrap();

    let file = fs::File::create(path).unwrap();
    let mut tar = tar::Builder::new(zstd::Encoder::new(file, 3).unwrap());
    for (name, bytes) in members {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o600);
        if name == member {
            header.set_size(limit as u64);
            let data = row.chain(io::repeat(b' ').take(spaces as u64));
            tar.append_data(&mut header, name, data).unwrap();
        } else {
            let contents = if name == "manifest.json" {
                &manifest
            } else {
                bytes
            };
            header.set_size(contents.len() as u64);
            tar.append_data(&mut header, name, contents.as_slice())
                .unwrap();
        }
    }
    tar.into_inner().unwrap().finish().unwrap();
}

async fn verify_restored(url: &str, doc_id: Uuid, tail: &[u8]) {
    let store = DbStore::connect(url).await.unwrap();
    let loaded = store.load_room_state(doc_id).await.unwrap();
    assert_eq!(loaded.tail_updates[0].update_blob, tail);
    let search = store
        .list_docs(&DocListQuery {
            q: Some("aardvark".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(search.items[0].id, doc_id);
    let audit = store
        .list_audit_logs(&AuditLogQuery::default())
        .await
        .unwrap();
    let previous_id = audit.items.iter().map(|entry| entry.id).max().unwrap();
    let id = store
        .insert_audit_log(NewAuditLog {
            actor_token_id: None,
            actor_user_id: None,
            actor_link_id: None,
            actor_anon_id: None,
            ip_addr: None,
            user_agent: None,
            doc_id: Some(doc_id),
            action: "test.after_restore".into(),
            metadata: json!({}),
        })
        .await
        .unwrap();
    assert!(id > previous_id);
    let seq = store
        .append_updates(
            doc_id,
            loaded.snapshot_epoch,
            &[PendingWalUpdate {
                actor_name: None,
                actor_user_id: None,
                actor_link_id: None,
                actor_key: "test:restored".into(),
                update_blob: tail.to_vec(),
            }],
            None,
            None,
        )
        .await
        .unwrap();
    assert!(seq > loaded.tail_updates[0].seq);
}

fn first_text(doc: &LoroDoc) -> LoroText {
    let Some(ValueOrContainer::Container(Container::List(blocks))) =
        doc.get_map("doc").get("children")
    else {
        panic!("missing blocks");
    };
    let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(0) else {
        panic!("missing paragraph");
    };
    let Some(ValueOrContainer::Container(Container::List(children))) = block.get("children") else {
        panic!("missing paragraph children");
    };
    let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(0) else {
        panic!("missing paragraph text");
    };
    text
}

async fn expect_update(reader: &mut support::RawWsClient, expected: &[u8]) {
    loop {
        let frame = reader.recv_binary().await;
        if frame.starts_with(&[MSG_SYNC, SYNC_UPDATE]) {
            assert_eq!(&frame[10..], expected);
            break;
        }
    }
}

async fn user(store: &DbStore, name: &str) -> Uuid {
    store
        .upsert_oidc_user("tests", name, &format!("{name}@example.com"), name, None, 3)
        .await
        .unwrap()
        .id
}

async fn session(store: &DbStore, cookies: CookiePolicy, user: Uuid) -> CookieJar {
    let token = generate_session_token();
    store
        .create_session(
            &sha256_bytes(&token),
            user,
            None,
            None,
            OffsetDateTime::now_utc() + Duration::days(1),
        )
        .await
        .unwrap();
    let mut jar = CookieJar::default();
    jar.absorb_set_cookies(&[format!("{}={token}", cookies.session_cookie_name())]);
    assert!(jar.get(cookies.session_cookie_name()).is_some());
    jar
}

fn assert_status(response: &HttpResp, expected: u16) {
    assert_eq!(response.status, expected, "{}", response.text());
}

struct Settings {
    config: PathBuf,
    data: PathBuf,
}

impl Settings {
    fn new(root: &Path, name: &str, url: &str) -> Self {
        let config = root.join(format!("{name}.toml"));
        let data = root.join(format!("{name}-data"));
        fs::write(
            &config,
            format!("[db]\nurl = {url:?}\n[storage]\ndata_dir = {data:?}\n"),
        )
        .unwrap();
        Self { config, data }
    }

    fn invoke(&self, action: &str, flag: &str, archive: &Path, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_paraph"))
            .arg(action)
            .arg(flag)
            .arg(archive)
            .arg("--config")
            .arg(&self.config)
            .args(extra)
            .output()
            .unwrap()
    }

    fn run(&self, action: &str, flag: &str, archive: &Path, extra: &[&str]) -> String {
        let output = self.invoke(action, flag, archive, extra);
        assert!(
            output.status.success(),
            "{action}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        String::from_utf8(output.stderr).unwrap()
    }
}

fn assert_failed(output: &Output, message: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(message), "{stderr}");
}

fn read_tar(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let file = fs::File::open(path).unwrap();
    let mut tar = tar::Archive::new(zstd::Decoder::new(file).unwrap());
    tar.entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_str().unwrap().to_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (path, bytes)
        })
        .collect()
}

fn write_tar(path: &Path, members: &BTreeMap<String, Vec<u8>>) {
    let file = fs::File::create(path).unwrap();
    let mut tar = tar::Builder::new(zstd::Encoder::new(file, 3).unwrap());
    for (name, bytes) in members {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o600);
        tar.append_data(&mut header, name, bytes.as_slice())
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

fn read_zip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let u16_at =
        |offset| u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap()) as usize;
    let u32_at = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    let end = bytes.len() - 22;
    assert_eq!(&bytes[end..end + 4], b"PK\x05\x06");
    let count = u16_at(end + 10);
    let mut central = u32_at(end + 16) as usize;
    assert_eq!(central + u32_at(end + 12) as usize, end);
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        assert_eq!(&bytes[central..central + 4], b"PK\x01\x02");
        assert_eq!(u16_at(central + 10), 0);
        let size = u32_at(central + 24) as usize;
        let name_len = u16_at(central + 28);
        let local = u32_at(central + 42) as usize;
        let name = &bytes[central + 46..central + 46 + name_len];
        assert_eq!(&bytes[local..local + 4], b"PK\x03\x04");
        assert_eq!(u16_at(local + 8), 0);
        assert_eq!(u16_at(local + 26), name_len);
        assert_eq!(&bytes[local + 30..local + 30 + name_len], name);
        let start = local + 30 + name_len + u16_at(local + 28);
        let data = &bytes[start..start + size];
        let crc = independent_crc32(data);
        assert_eq!(crc, u32_at(central + 16));
        assert_eq!(crc, u32_at(local + 14));
        assert!(entries
            .insert(String::from_utf8_lossy(name).into_owned(), data.to_vec())
            .is_none());
        central += 46 + name_len + u16_at(central + 30) + u16_at(central + 32);
    }
    assert_eq!(central, end);
    entries
}

fn independent_crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}
