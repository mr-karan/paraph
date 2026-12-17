use crate::support::{
    http_req, http_req_with_headers, CookieJar, EphemeralPostgres, EphemeralSqlite,
};
use paraph_server::{build_app, cli::seed_demo, Config, DbStore};
use std::net::SocketAddr;
use tokio::net::TcpListener;

#[tokio::test]
async fn sqlite_public_demo() {
    exercise(EphemeralSqlite::create().url()).await;
}

#[tokio::test]
async fn postgres_public_demo() {
    exercise(EphemeralPostgres::start().url()).await;
}

async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    seed_demo(&store, false).await.unwrap();
    assert!(seed_demo(&store, false)
        .await
        .unwrap_err()
        .to_string()
        .contains("--reset"));
    let prior = store.get_doc_by_slug("jobs-rfc").await.unwrap().unwrap().id;
    let old = store.load_room_state(prior).await.unwrap();
    seed_demo(&store, true).await.unwrap();
    let replacement = store.get_doc_by_slug("jobs-rfc").await.unwrap().unwrap();
    let room = store.load_room_state(replacement.id).await.unwrap();
    assert!(room.restore_epoch > old.restore_epoch);
    assert_eq!(room.restore_epoch, room.snapshot_epoch);
    assert!(store.get_doc_by_id(prior).await.unwrap().is_none());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = Config::default();
    let mailbox = TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.smtp.enabled = true;
    cfg.smtp.host = "127.0.0.1".into();
    cfg.smtp.port = mailbox.local_addr().unwrap().port();
    cfg.smtp.from = "fernway@demo.invalid".into();
    cfg.demo.enabled = true;
    cfg.demo.max_signins_per_network = 4;
    cfg.demo.max_sockets_per_guest = 1;
    cfg.demo.max_database_bytes = 16 * 1024 * 1024;
    cfg.crdt.compact_op_threshold = 1;
    cfg.demo.max_doc_bytes = 16_384;
    cfg.server.trusted_proxies = vec!["127.0.0.1/32".into()];
    cfg.app.public_url = format!("http://{addr}");
    let (app, hub) = build_app(cfg.clone(), store.clone());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let mut jar = CookieJar::default();
    let guest = http_req(addr, "POST", "/api/v1/auth/guest", Some(&mut jar), None).await;
    assert_eq!(guest.status, 200, "{}", guest.text());
    let me = http_req(addr, "GET", "/api/v1/auth/me", Some(&mut jar), None)
        .await
        .json();
    assert!((1..=3600).contains(&me["data"]["demoRemainingSeconds"].as_i64().unwrap()));
    let user = &me["data"]["user"];
    assert!(user["displayName"].as_str().unwrap().starts_with("Guest "));
    assert_eq!(user["isInstanceAdmin"], false);
    let mut folders = std::collections::HashSet::new();
    for slug in [
        "jobs-rfc",
        "spring-launch",
        "incident-review",
        "oncall-runbook",
        "checkout-metrics",
        "weekly-notes",
    ] {
        let doc = http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{slug}"),
            Some(&mut jar),
            None,
        )
        .await
        .json();
        assert_eq!(
            doc["data"]["effectiveRole"]
                .as_str()
                .unwrap()
                .to_lowercase(),
            "edit"
        );
        folders.insert(doc["data"]["folderId"].as_str().unwrap().to_owned());
    }
    assert_eq!(folders.len(), 2);
    for slug in [
        "self-hosting",
        "authentication",
        "mcp-agents",
        "git-sync",
        "architecture",
    ] {
        let guide = http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{slug}"),
            Some(&mut jar),
            None,
        )
        .await
        .json();
        assert_eq!(
            guide["data"]["effectiveRole"]
                .as_str()
                .unwrap()
                .to_lowercase(),
            "suggest",
            "{slug}"
        );
    }
    let rfc = store.get_doc_by_slug("jobs-rfc").await.unwrap().unwrap();
    let rfc_path = format!("/api/v1/docs/{}", rfc.id);
    let backlinks = http_req(
        addr,
        "GET",
        &format!("{rfc_path}/backlinks"),
        Some(&mut jar),
        None,
    )
    .await
    .json();
    assert!(backlinks["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|link| link["slug"] == "oncall-runbook"));
    let review_request = http_req_with_headers(
        addr,
        "POST",
        &format!("{rfc_path}/review-request"),
        Some(&mut jar),
        Some(&serde_json::json!({"reviewerIds":[rfc.owner_id]})),
        &[
            ("User-Agent", "visitor-browser"),
            ("X-Forwarded-For", "192.0.2.44"),
        ],
    )
    .await;
    assert_eq!(review_request.status, 200, "{}", review_request.text());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), mailbox.accept())
            .await
            .is_err(),
        "demo review requests must not contact SMTP"
    );
    let threads = store.list_comments(rfc.id, None).await.unwrap();
    assert_eq!(threads.comments.len(), 2);
    let discussion = threads
        .comments
        .iter()
        .find(|c| c.suggestion_id.is_some())
        .unwrap();
    let rollout = threads
        .comments
        .iter()
        .find(|c| c.suggestion_id.is_none())
        .unwrap();
    for thread in &threads.comments {
        assert!(thread.start_cursor.is_some() && !thread.anchor_orphaned);
        assert_eq!(thread.messages.len(), 3);
    }
    assert_eq!(discussion.messages[0].mentions.len(), 1);
    assert_eq!(discussion.messages[2].display_name, "Maya Ferreira");
    assert!(rollout.messages[0].body_md.contains("@[Fernway](team:"));
    assert_eq!(rollout.messages[0].mentions.len(), 5);
    let replica = loro::LoroDoc::new();
    replica.import(&room.snapshot_blob).unwrap();
    let marks = paraph_core::extract_open_suggestions(&replica).unwrap();
    assert_eq!(marks.len(), 6);
    assert_eq!(rfc.open_suggestions_count, 6);
    use paraph_core::SuggestionKind::{Delete, Insert, Replace};
    for (name, kind) in [
        ("Priya Nair", Replace),
        ("Jonas Lind", Delete),
        ("Elena Rostova", Insert),
        ("Samir Okafor", Replace),
        ("Claude · via Maya Ferreira", Insert),
        ("Cursor · via Priya Nair", Replace),
    ] {
        let mark = marks.iter().find(|mark| mark.author_name == name).unwrap();
        assert_eq!(mark.kind, kind, "{name}");
        if name.starts_with("Claude") {
            assert_eq!(discussion.suggestion_id.as_deref(), Some(mark.id.as_str()));
            let first = &discussion.messages[0];
            assert_eq!(first.display_name, name);
            assert_eq!(
                mark.author_id,
                format!(
                    "user:{}/token:{}",
                    first.author_user_id.unwrap(),
                    first.author_token_id.unwrap()
                )
            );
        }
        if name.starts_with("Cursor") {
            assert!(mark.author_id.contains("/token:"));
        }
    }
    let incident = store
        .get_doc_by_slug("incident-review")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(incident.open_suggestions_count, 2);
    assert_eq!(
        store
            .list_comments(incident.id, None)
            .await
            .unwrap()
            .comments
            .len(),
        1
    );
    let runbook = store
        .get_doc_by_slug("oncall-runbook")
        .await
        .unwrap()
        .unwrap();
    let current = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{}/approvals", runbook.id),
        Some(&mut jar),
        None,
    )
    .await
    .json();
    assert_eq!(current["data"]["reviewStatus"], "approved");
    let launch = store
        .get_doc_by_slug("spring-launch")
        .await
        .unwrap()
        .unwrap();
    let review = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{}/approvals", launch.id),
        Some(&mut jar),
        None,
    )
    .await
    .json();
    assert_eq!(
        review["data"]["reviewStatus"], "approved_outdated",
        "{review}"
    );
    let export = http_req(
        addr,
        "GET",
        &format!("{rfc_path}/export?format=md"),
        Some(&mut jar),
        None,
    )
    .await;
    assert_eq!(export.status, 200);
    assert!(export.text().contains("312 order emails"));
    assert!(export.text().contains("[[incident-review]]"));
    for (method, path) in [
        ("POST", format!("{rfc_path}/attachments")),
        ("POST", format!("{rfc_path}/share-links")),
        ("POST", "/api/v1/tokens".into()),
        ("POST", "/mcp".into()),
        ("POST", "/api/v1/admin/webhooks".into()),
        ("GET", "/admin".into()),
        ("GET", "/api/v1/admin/overview".into()),
        ("POST", "/api/v1/admin/teams".into()),
        ("POST", format!("{rfc_path}/teams")),
        (
            "PATCH",
            format!("/api/v1/folders/{}", folders.iter().next().unwrap()),
        ),
        (
            "DELETE",
            format!("/api/v1/folders/{}", folders.iter().next().unwrap()),
        ),
    ] {
        let patch = serde_json::json!({"name": "Visitor rename"});
        let response = http_req(
            addr,
            method,
            &path,
            Some(&mut jar),
            (method == "PATCH").then_some(&patch),
        )
        .await;
        assert_eq!(response.status, 403, "{method} {path}");
        assert_eq!(response.json()["error"]["code"], "DEMO_RESTRICTED");
    }
    let audits = store.list_audit_logs(&Default::default()).await.unwrap();
    assert!(audits
        .items
        .iter()
        .any(|entry| entry.doc_id == Some(rfc.id) && entry.action == "approval.requested"));
    assert!(audits
        .items
        .iter()
        .all(|entry| entry.ip_addr.is_none() && entry.user_agent.is_none()));
    let mut guest_doc = String::new();
    for attempt in 0..9 {
        let res = http_req(addr, "POST", "/api/v1/docs", Some(&mut jar), None).await;
        if attempt == 8 {
            assert_eq!(res.status, 429);
        } else {
            assert!((200..300).contains(&res.status), "{}", res.text());
            if attempt == 0 {
                guest_doc = res.json()["data"]["id"].as_str().unwrap().to_owned();
                check_demo_ws_size_limit(addr, &guest_doc, &jar).await;
            }
        }
    }
    let import = format!("{rfc_path}/import-markdown");
    let oversized = serde_json::json!({"markdown": "x".repeat(128 * 1024)});
    assert_eq!(
        http_req(addr, "POST", &import, Some(&mut jar), Some(&oversized))
            .await
            .status,
        413
    );
    for attempt in 0..6 {
        let payload = serde_json::json!({"markdown": format!("Revision {attempt}")});
        let res = http_req(addr, "POST", &import, Some(&mut jar), Some(&payload)).await;
        assert_eq!(
            res.status,
            if attempt == 5 { 429 } else { 200 },
            "{}",
            res.text()
        );
    }
    let versions = format!("{rfc_path}/versions");
    let label = serde_json::json!({"label": "Checkpoint"});
    for expected in [201, 409] {
        let response = http_req(addr, "POST", &versions, Some(&mut jar), Some(&label)).await;
        assert_eq!(response.status, expected, "{}", response.text());
    }
    for _ in 2..=10 {
        let res = http_req(addr, "POST", &versions, Some(&mut jar), Some(&label)).await;
        assert_eq!(res.status, 409);
    }
    let auto_versions = http_req(addr, "GET", &versions, Some(&mut jar), None)
        .await
        .json();
    assert_eq!(
        auto_versions["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "auto")
            .count(),
        1
    );
    let doc = store
        .get_doc_by_slug("oncall-runbook")
        .await
        .unwrap()
        .unwrap();
    let path = format!("/api/v1/docs/{}", doc.id);
    let nomination = serde_json::json!({"reviewerIds": [user["id"]]});
    let response = http_req(
        addr,
        "POST",
        &format!("{path}/review-request"),
        Some(&mut jar),
        Some(&nomination),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text());
    for i in 0..8 {
        let approval = serde_json::json!({"status":"approved","note":format!("Review {i}"),"expectedFrontiersHash":response.json()["data"]["frontiersHash"]});
        let r = http_req(
            addr,
            "POST",
            &format!("{path}/approvals"),
            Some(&mut jar),
            Some(&approval),
        )
        .await;
        assert_eq!(r.status, if i == 7 { 429 } else { 200 }, "{}", r.text());
    }
    let history = http_req(
        addr,
        "GET",
        &format!("{path}/versions"),
        Some(&mut jar),
        None,
    )
    .await
    .json();
    assert_eq!(
        history["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "approval" && v["createdBy"] == user["id"])
            .count(),
        1
    );
    for i in 0..=16 {
        let folder = serde_json::json!({"name":format!("Folder {i}")});
        let r = http_req(
            addr,
            "POST",
            "/api/v1/folders",
            Some(&mut jar),
            Some(&folder),
        )
        .await;
        assert_eq!(r.status, if i == 16 { 429 } else { 201 }, "{}", r.text());
    }
    let comments = format!("{path}/comments");
    let body = serde_json::json!({"bodyMd":"First message"});
    let r = http_req(addr, "POST", &comments, Some(&mut jar), Some(&body)).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let thread = r.json()["data"]["comment"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let replies = format!("{comments}/{thread}/messages");
    for i in 1..32 {
        let r = http_req(addr, "POST", &replies, Some(&mut jar), Some(&body)).await;
        assert_eq!(r.status, 201, "reply {i}: {}", r.text());
    }
    for (method, path) in [
        ("POST", comments),
        ("POST", replies.clone()),
        ("PATCH", format!("{replies}/{}", uuid::Uuid::now_v7())),
    ] {
        let r = http_req(addr, method, &path, Some(&mut jar), Some(&body)).await;
        assert_eq!(r.status, 429);
    }
    for attempt in 0..5 {
        let res = http_req_with_headers(
            addr,
            "POST",
            "/api/v1/auth/guest",
            None,
            None,
            &[("X-Forwarded-For", &format!("2001:db8:1:{attempt:x}::1"))],
        )
        .await;
        assert_eq!(res.status, if attempt == 4 { 429 } else { 200 });
    }
    assert_eq!(
        http_req_with_headers(
            addr,
            "POST",
            "/api/v1/auth/guest",
            None,
            None,
            &[("X-Forwarded-For", "192.0.2.6")]
        )
        .await
        .status,
        200
    );
    let (mut ws, status, _) = crate::support::handshake_ws_auth(addr, &guest_doc, &jar).await;
    if url.starts_with("sqlite:") {
        let db = sqlx::SqlitePool::connect(url).await.unwrap();
        sqlx::query("INSERT INTO audit_logs(action) VALUES (hex(zeroblob(9000000)))")
            .execute(&db)
            .await
            .unwrap();
    } else {
        let db = sqlx::PgPool::connect(url).await.unwrap();
        sqlx::query("INSERT INTO audit_logs(action) SELECT repeat(md5(i::text),32) FROM generate_series(1,18000) i").execute(&db).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let r = http_req(addr, "POST", "/api/v1/auth/guest", None, None).await;
    assert_eq!(r.status, 507);
    assert_eq!(r.json()["error"]["code"], "DEMO_FULL");
    assert_eq!(
        http_req(addr, "GET", &rfc_path, Some(&mut jar), None)
            .await
            .status,
        200
    );
    let audit_rows = || async {
        if url.starts_with("sqlite:") {
            let db = sqlx::SqlitePool::connect(url).await.unwrap();
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_logs")
                .fetch_one(&db)
                .await
                .unwrap()
        } else {
            let db = sqlx::PgPool::connect(url).await.unwrap();
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_logs")
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let before = audit_rows().await;
    for format in ["md", "critic", "zip"] {
        let path = format!("{rfc_path}/export?format={format}");
        assert_eq!(
            http_req(addr, "GET", &path, Some(&mut jar), None)
                .await
                .status,
            200
        );
    }
    assert_eq!(audit_rows().await, before);
    ws.send_binary(&paraph_server::rooms::protocol::encode_sync_update(
        status.snapshot_epoch,
        &[],
    ))
    .await;
    loop {
        if let crate::support::WsFrame::Close(code) = ws.recv_next().await {
            assert_eq!(code, 4507);
            break;
        }
    }
    task.abort();
    hub.shutdown_all().await.unwrap();
    seed_demo(&store, true).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, hub) = build_app(cfg, store);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    assert_eq!(
        http_req(addr, "POST", "/api/v1/auth/guest", None, None)
            .await
            .status,
        200
    );
    server.abort();
    hub.shutdown_all().await.unwrap();
}

async fn check_demo_ws_size_limit(addr: SocketAddr, doc: &str, jar: &CookieJar) {
    let (mut ws, status, _) = crate::support::handshake_ws_auth(addr, doc, jar).await;
    let mut extra =
        crate::support::RawWsClient::connect(addr, &format!("/api/v1/docs/{doc}/ws"), Some(jar))
            .await
            .unwrap();
    assert!(matches!(
        extra.recv_next().await,
        crate::support::WsFrame::Close(4429)
    ));
    let oversized =
        paraph_server::rooms::protocol::encode_sync_update(status.snapshot_epoch, &vec![0; 16_385]);
    ws.send_binary(&oversized).await;
    loop {
        if let crate::support::WsFrame::Close(code) = ws.recv_next().await {
            assert_eq!(code, 1009);
            break;
        }
    }
}

#[tokio::test]
async fn demo_startup_preserves_normal_workspace() {
    let db = EphemeralSqlite::create();
    let store = DbStore::connect(db.url()).await.unwrap();
    let user = store
        .upsert_oidc_user(
            "issuer",
            "subject",
            "real@example.org",
            "Real user",
            None,
            1,
        )
        .await
        .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_paraph"))
        .arg("serve")
        .env_clear()
        .env("PARAPH__SERVER__LISTEN", "127.0.0.1:0")
        .env("PARAPH__DB__URL", db.url())
        .env("PARAPH__DEMO__ENABLED", "true")
        .env("PARAPH__DEMO__RESET_INTERVAL", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stdout);
    assert!(
        error.contains("demo mode refuses to reset an unmarked"),
        "{error}"
    );
    assert!(store.get_user_by_id(user.id).await.unwrap().is_some());
}

#[tokio::test]
async fn sqlite_reset_reclaims_unused_pages() {
    let db = EphemeralSqlite::create();
    let store = DbStore::connect(db.url()).await.unwrap();
    seed_demo(&store, false).await.unwrap();
    let pool = sqlx::SqlitePool::connect(db.url()).await.unwrap();
    sqlx::raw_sql("CREATE TABLE scratch (data BLOB); INSERT INTO scratch VALUES (zeroblob(2097152)); DROP TABLE scratch;")
        .execute(&pool).await.unwrap();
    let free_pages = || sqlx::query_scalar::<_, i64>("PRAGMA freelist_count").fetch_one(&pool);
    assert!(free_pages().await.unwrap() > 0);
    seed_demo(&store, true).await.unwrap();
    assert_eq!(free_pages().await.unwrap(), 0);
}
