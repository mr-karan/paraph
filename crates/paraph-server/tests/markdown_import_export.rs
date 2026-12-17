mod support;

use std::net::SocketAddr;

use argon2::password_hash::Encoding;
use loro::cursor::Side;
use loro::{Container, ContainerTrait, LoroDoc, LoroText, ValueOrContainer};
use paraph_core::{project_markdown, MarkdownExportMode, Role};
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::tokens::{generate_session_token, sha256_bytes};
use paraph_server::rooms::protocol::{
    decode_inbound_frame, InboundWireFrame, MSG_SYNC, SYNC_COMMITTED,
};
use paraph_server::store::{AuditLogQuery, CreateDocInput};
use paraph_server::{build_app, Config, DbStore};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use tokio::net::TcpListener;
use uuid::Uuid;

use support::{
    handshake_ws_auth, http_req, CookieJar, EphemeralPostgres, EphemeralSqlite, HttpResp,
    RawWsClient,
};

#[tokio::test]
async fn sqlite_markdown_import_and_export() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}

#[tokio::test]
async fn postgres_markdown_import_and_export() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}

async fn exercise(db_url: &str) {
    let store = DbStore::connect(db_url).await.unwrap();
    let owner = store
        .upsert_oidc_user("test", "alice", "alice@example.com", "Alice", None, 0)
        .await
        .unwrap();
    let suggester = store
        .upsert_oidc_user("test", "bob", "bob@example.com", "Bob", None, 1)
        .await
        .unwrap();
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner.id),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .upsert_doc_member(doc.id, suggester.id, Role::Suggest, owner.id)
        .await
        .unwrap();

    let mut read_only_users = Vec::new();
    for (name, role) in [("commenter", Role::Comment), ("viewer", Role::View)] {
        let user = store
            .upsert_oidc_user("test", name, &format!("{name}@example.com"), name, None, 0)
            .await
            .unwrap();
        store
            .upsert_doc_member(doc.id, user.id, role, owner.id)
            .await
            .unwrap();
        read_only_users.push(user.id);
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config::default();
    config.app.public_url = format!("http://{addr}");
    config.server.max_doc_bytes = 16 * 1024;
    let cookies = CookiePolicy::from_public_url(&config.app.public_url);
    let owner_id = owner.id;
    let mut owner = session(&store, cookies, owner_id).await;
    let mut suggester = session(&store, cookies, suggester.id).await;
    let (app, hub) = build_app(config, store.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let source = "See [the guide](docs/index.md) and ![shot](./assets/a.png).\n\n[![CI](https://img.shields.io/a)](https://example.com/build)\n\nA claim.[^1]\n\n[^1]: note\n\n    Second paragraph.\n\n1. [x] deploy\n2. [ ] rollback";
    let response = http_req(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&mut owner),
        Some(&json!({"title":"Repository", "markdown":format!("{source}\n\n<b>text</b>")})),
    )
    .await;
    assert_status(&response, 201);
    let created = response.json();
    assert!(created["warnings"][0].as_str().unwrap().contains("HTML"));
    let repo_path = format!("/api/v1/docs/{}", created["data"]["id"].as_str().unwrap());
    let response = http_req(
        addr,
        "GET",
        &format!("{repo_path}/export?format=md"),
        Some(&mut owner),
        None,
    )
    .await;
    assert_status(&response, 200);
    assert!(response.text().starts_with(source), "{}", response.text());
    let response = http_req(
        addr,
        "POST",
        &format!("{repo_path}/import-markdown"),
        Some(&mut owner),
        Some(&json!({"markdown":"---\ntitle: Demo\n---\n\nBody"})),
    )
    .await;
    assert_status(&response, 200);
    assert!(response.json()["data"]["warnings"][0]
        .as_str()
        .unwrap()
        .contains("Front matter"));

    let path = format!("/api/v1/docs/{}", doc.id);
    let import = format!("{path}/import-markdown");
    let (mut peer, _, live) = handshake_ws_auth(addr, &doc.id.to_string(), &owner).await;

    for user in read_only_users {
        let mut jar = session(&store, cookies, user).await;
        for mode in ["edit", "suggest"] {
            let response = http_req(
                addr,
                "POST",
                &import,
                Some(&mut jar),
                Some(&json!({ "markdown": "Read-only revision", "mode": mode })),
            )
            .await;
            assert_status(&response, 403);
        }
    }
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut owner),
        Some(&json!({ "markdown": "x".repeat(2 * 1024 * 1024 + 1) })),
    )
    .await;
    assert_status(&response, 413);
    let oversized = response.json();
    assert_eq!(oversized["error"]["code"], "MARKDOWN_TOO_LARGE");
    assert_eq!(
        oversized["error"]["message"],
        "A Markdown revision must be at most 2 MiB"
    );

    let baseline = "🐈 Documented anchor persisted\n\nThe original paragraph.\n";
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut owner),
        Some(&json!({ "markdown": baseline })),
    )
    .await;
    assert_status(&response, 200);
    apply_next_update(&mut peer, &live).await;
    let committed = peer.recv_binary().await;
    assert_eq!(committed[..2], [MSG_SYNC, SYNC_COMMITTED]);
    assert_eq!(
        loro::VersionVector::decode(&committed[2..]).unwrap(),
        live.oplog_vv()
    );
    let anchored = paragraph(&live, 0);
    let edited = paragraph(&live, 1);
    let start = anchored.get_cursor(13, Side::Right).unwrap();
    let end = anchored.get_cursor(18, Side::Left).unwrap();
    let start_cursor = base64(&start.encode());
    let end_cursor = base64(&end.encode());
    let body = format!(
        "{}Keep this wording",
        "Review the implementation and its rationale. ".repeat(5)
    );
    let response = http_req(
        addr,
        "POST",
        &format!("{path}/comments"),
        Some(&mut owner),
        Some(&json!({
            "bodyMd": body,
            "quotedText": "anchor",
            "startCursor": start_cursor,
            "endCursor": end_cursor,
        })),
    )
    .await;
    assert_status(&response, 201);
    let comment_id = response.json()["data"]["comment"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let revised = "🐈 Documented anchor persisted\n\nThe revised paragraph.\n";
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut owner),
        Some(&json!({ "markdown": revised })),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(
        response.json()["data"],
        json!({
            "blocksUnchanged": 1,
            "blocksModified": 1,
            "blocksInserted": 0,
            "blocksDeleted": 0,
            "supersededSuggestionIds": [],
            "warnings": [],
        })
    );
    apply_next_update(&mut peer, &live).await;
    assert_eq!(paragraph(&live, 0).id(), anchored.id());
    assert_eq!(paragraph(&live, 1).id(), edited.id());
    let start_pos = live.get_cursor_pos(&start).unwrap().current.pos;
    let end_pos = live.get_cursor_pos(&end).unwrap().current.pos + 1;
    assert_eq!(anchored.slice(start_pos, end_pos).unwrap(), "anchor");
    assert_eq!(markdown(&live).trim(), revised.trim());

    let proposed = "🐈 Recovered anchor survived\n\nThe revised paragraph!\n";
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut suggester),
        Some(&json!({ "markdown": proposed, "mode": "edit" })),
    )
    .await;
    assert_status(&response, 403);
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut suggester),
        Some(&json!({ "markdown": proposed, "mode": "suggest" })),
    )
    .await;
    assert_status(&response, 200);
    assert_eq!(response.json()["data"]["blocksModified"], 2);
    apply_next_update(&mut peer, &live).await;
    assert_eq!(markdown(&live).trim(), revised.trim());

    // Accept on a replica to check the actual CRDT targets of the stored comment cursors.
    let accepted = live.fork();
    paraph_core::accept_all_suggestions(&accepted).unwrap();
    assert_eq!(markdown(&accepted).trim(), proposed.trim());
    let first = accepted.get_cursor_pos(&start).unwrap();
    let last = accepted.get_cursor_pos(&end).unwrap();
    assert!(first.update.is_none() && last.update.is_none());
    assert_eq!(
        paragraph(&accepted, 0)
            .slice(first.current.pos, last.current.pos + 1)
            .unwrap(),
        "anchor"
    );

    let critic_path = format!("{path}/export?format=critic");
    let response = http_req(addr, "GET", &critic_path, Some(&mut owner), None).await;
    assert_status(&response, 200);
    assert!(response
        .header("content-type")
        .unwrap()
        .starts_with("text/markdown"));
    let comment = format!("{{==anchor==}}{{>>Alice: {body}<<}}");
    assert!(response.text().contains(&comment), "{}", response.text());
    assert!(
        response.text().contains("The revised paragraph{~~.~>!~~}"),
        "{}",
        response.text()
    );

    let response = http_req(
        addr,
        "GET",
        &format!("{path}/export?format=zip"),
        Some(&mut owner),
        None,
    )
    .await;
    assert_status(&response, 200);
    assert!(response
        .as_ref()
        .windows(comment.len())
        .any(|window| window == comment.as_bytes()));

    let response = http_req(
        addr,
        "POST",
        &format!("{path}/comments/{comment_id}/resolve"),
        Some(&mut owner),
        None,
    )
    .await;
    assert_status(&response, 200);
    let response = http_req(addr, "GET", &critic_path, Some(&mut owner), None).await;
    assert_status(&response, 200);
    assert!(!response.text().contains(&comment));

    // Exceed the room's document cap while keeping the request within the Markdown cap.
    let large_revision = (0..3000)
        .map(|_| Uuid::now_v7().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let response = http_req(
        addr,
        "POST",
        &import,
        Some(&mut owner),
        Some(&json!({ "markdown": large_revision })),
    )
    .await;
    assert_status(&response, 409);
    assert_eq!(
        response.json()["error"]["code"],
        "MARKDOWN_IMPORT_UNCONFIRMED"
    );

    let trashed = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner_id),
            ..Default::default()
        })
        .await
        .unwrap();
    store.trash_doc(trashed.id).await.unwrap();
    let response = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{}/import-markdown", trashed.id),
        Some(&mut owner),
        Some(&json!({ "markdown": "Trashed revision" })),
    )
    .await;
    assert_status(&response, 410);

    peer.send_close().await;
    hub.shutdown_all().await.unwrap();
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());

    let state = store.load_room_state(doc.id).await.unwrap();
    let persisted = LoroDoc::new();
    if !state.snapshot_blob.is_empty() {
        persisted.import(&state.snapshot_blob).unwrap();
    }
    for update in state.tail_updates {
        persisted.import(&update.update_blob).unwrap();
    }
    assert_eq!(markdown(&persisted).trim(), revised.trim());
    let audit = store
        .list_audit_logs(&AuditLogQuery {
            actor_user_id: None,
            doc_id: Some(doc.id),
            action: Some("doc.imported_markdown".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.items.len(), 4);
    assert_eq!(
        audit
            .items
            .iter()
            .filter(|item| item.metadata["outcome"] == "unconfirmed")
            .count(),
        1
    );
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
    let name = cookies.session_cookie_name();
    jar.absorb_set_cookies(&[format!("{name}={token}")]);
    assert_eq!(jar.get(name), Some(token.as_str()));
    jar
}

fn base64(bytes: &[u8]) -> String {
    let mut buffer = vec![0; Encoding::B64.encoded_len(bytes)];
    Encoding::B64.encode(bytes, &mut buffer).unwrap().to_owned()
}

fn assert_status(response: &HttpResp, status: u16) {
    assert_eq!(response.status, status, "{}", response.text());
}

fn markdown(doc: &LoroDoc) -> String {
    project_markdown(doc, MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown
}

fn paragraph(doc: &LoroDoc, index: usize) -> LoroText {
    let Some(ValueOrContainer::Container(Container::List(blocks))) =
        doc.get_map("doc").get("children")
    else {
        panic!("missing blocks");
    };
    let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(index) else {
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

async fn apply_next_update(peer: &mut RawWsClient, doc: &LoroDoc) {
    loop {
        let frame = peer.recv_binary().await;
        if let Ok(InboundWireFrame::SyncUpdate { loro_bytes, .. }) = decode_inbound_frame(&frame) {
            doc.import(loro_bytes).unwrap();
            return;
        }
    }
}

#[tokio::test]
async fn sqlite_failed_batch_is_retained() {
    let db = EphemeralSqlite::create();
    failed_batch(db.url()).await;
}

#[tokio::test]
async fn postgres_failed_batch_is_retained() {
    let db = EphemeralPostgres::start();
    failed_batch(db.url()).await;
}

async fn fail_writes(url: &str, fail: bool) {
    if url.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(url).await.unwrap();
        sqlx::raw_sql(if fail {
            "CREATE TRIGGER fail_updates BEFORE INSERT ON doc_updates BEGIN SELECT RAISE(FAIL, 'injected'); END;
             CREATE TRIGGER fail_snapshots BEFORE INSERT ON doc_snapshots BEGIN SELECT RAISE(FAIL, 'injected'); END;"
        } else {
            "DROP TRIGGER fail_updates; DROP TRIGGER fail_snapshots;"
        }).execute(&pool).await.unwrap();
        pool.close().await;
    } else {
        let pool = sqlx::PgPool::connect(url).await.unwrap();
        sqlx::raw_sql(if fail {
            "CREATE FUNCTION fail_save() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected'; END; $$;
             CREATE TRIGGER fail_updates BEFORE INSERT ON doc_updates FOR EACH ROW EXECUTE FUNCTION fail_save();
             CREATE TRIGGER fail_snapshots BEFORE INSERT ON doc_snapshots FOR EACH ROW EXECUTE FUNCTION fail_save();"
        } else {
            "DROP TRIGGER fail_updates ON doc_updates; DROP TRIGGER fail_snapshots ON doc_snapshots; DROP FUNCTION fail_save();"
        }).execute(&pool).await.unwrap();
        pool.close().await;
    }
}

async fn failed_batch(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let owner = store
        .upsert_oidc_user("test", "author", "author@example.com", "Author", None, 0)
        .await
        .unwrap();
    let doc = store
        .create_doc(CreateDocInput {
            owner_id: Some(owner.id),
            ..Default::default()
        })
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config::default();
    config.app.public_url = format!("http://{addr}");
    config.server.idle_unload_secs = 1;
    config.crdt.wal_flush_ms = 30000;
    let mut jar = session(
        &store,
        CookiePolicy::from_public_url(&config.app.public_url),
        owner.id,
    )
    .await;
    let (app, hub) = build_app(config, store.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let path = format!("/api/v1/docs/{}", doc.id);
    let import = format!("{path}/import-markdown");
    let ok = http_req(
        addr,
        "POST",
        &import,
        Some(&mut jar),
        Some(&json!({"markdown":"before"})),
    )
    .await;
    assert_status(&ok, 200);
    assert_eq!(
        store
            .get_doc_content_md(doc.id)
            .await
            .unwrap()
            .unwrap()
            .trim(),
        "before"
    );
    fail_writes(url, true).await;
    let failed = http_req(
        addr,
        "POST",
        &import,
        Some(&mut jar),
        Some(&json!({"markdown":"after"})),
    )
    .await;
    assert_status(&failed, 409);
    assert_eq!(
        failed.json()["error"]["code"],
        "MARKDOWN_IMPORT_UNCONFIRMED"
    );
    assert!(hub.shutdown_all().await.is_err());
    let trash = http_req(addr, "DELETE", &path, Some(&mut jar), None).await;
    assert_status(&trash, 500);
    tokio::time::sleep(std::time::Duration::from_millis(1400)).await;
    assert_eq!(hub.active_room_count(), 1);
    // Let the first shutdown attempt fail, then recover before its retry.
    let shutdown = hub.shutdown_all();
    tokio::pin!(shutdown);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(125), &mut shutdown)
            .await
            .is_err()
    );
    fail_writes(url, false).await;
    shutdown.await.unwrap();
    assert_eq!(hub.active_room_count(), 0);
    assert_eq!(
        store
            .get_doc_content_md(doc.id)
            .await
            .unwrap()
            .unwrap()
            .trim(),
        "after"
    );
    server.abort();
}
