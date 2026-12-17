mod support;
use paraph_core::Role;
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::tokens::{generate_session_token, sha256_bytes};
use paraph_server::rooms::protocol::{AuthStatusPayload, MSG_AUTH_STATUS};
use paraph_server::store::DEFAULT_OWNER_ID;
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use std::net::SocketAddr;
use support::{
    handshake_ws_auth, http_req, CookieJar, EphemeralPostgres, EphemeralSqlite, RawWsClient,
    TempDir, WsFrame,
};
use tokio::net::TcpListener;
use uuid::Uuid;

#[tokio::test]
async fn sqlite_teams_and_admin() {
    let db = EphemeralSqlite::create();
    let restore = EphemeralSqlite::create();
    exercise(db.url(), restore.url()).await;
}
#[tokio::test]
async fn postgres_teams_and_admin() {
    let db = EphemeralPostgres::start();
    let restore = EphemeralPostgres::start();
    exercise(db.url(), restore.url()).await;
}

async fn session(store: &DbStore, id: Uuid) -> CookieJar {
    let token = generate_session_token();
    store
        .create_session(
            &sha256_bytes(&token),
            id,
            None,
            None,
            time::OffsetDateTime::now_utc() + time::Duration::days(1),
        )
        .await
        .unwrap();
    let mut jar = CookieJar::default();
    let name = CookiePolicy::from_public_url("http://localhost").session_cookie_name();
    jar.absorb_set_cookies(&[format!("{name}={token}")]);
    assert!(jar.get(name).is_some());
    jar
}

async fn closed(peer: &mut RawWsClient) {
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        let mut revoked = false;
        loop {
            match peer.recv_next().await {
                WsFrame::Binary(frame) if frame.starts_with(&[MSG_AUTH_STATUS, 0]) => {
                    let status: AuthStatusPayload = serde_json::from_slice(&frame[2..]).unwrap();
                    revoked |= status.error_code.as_deref() == Some("ERR_ACCESS_REVOKED");
                }
                WsFrame::Close(code) => {
                    assert!(revoked, "expected ERR_ACCESS_REVOKED before close");
                    assert_eq!(code, 4401);
                    break;
                }
                WsFrame::Binary(_) => {}
            }
        }
    })
    .await
    .expect("room must promptly close a revoked connection");
}
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: &CookieJar,
    body: Option<Value>,
    status: u16,
) -> Value {
    let res = http_req(addr, method, path, Some(&mut jar.clone()), body.as_ref()).await;
    assert!(res
        .header("content-type")
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(res.status, status, "{method} {path}: {}", res.text());
    res.json()[if status >= 400 { "error" } else { "data" }].clone()
}
async fn exercise(url: &str, restore: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let member = store
        .upsert_oidc_user("test", "member", "member@example.org", "Member", None, 2)
        .await
        .unwrap();
    let admin = session(&store, DEFAULT_OWNER_ID).await;
    let member_jar = session(&store, member.id).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = Config::default();
    cfg.app.public_url = format!("http://{addr}");
    let (app, hub) = build_app(cfg, store.clone());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    macro_rules! api {
        ($method:literal,$path:expr,$jar:expr,$status:literal) => {
            request(addr, $method, $path.as_ref(), $jar, None, $status).await
        };
        ($method:literal,$path:expr,$jar:expr,$status:literal,$body:expr) => {
            request(addr, $method, $path.as_ref(), $jar, Some($body), $status).await
        };
    }
    for path in ["/api/v1/admin/overview", "/api/v1/admin/audit-logs"] {
        assert_eq!(
            api!("GET", path, &CookieJar::default(), 401)["code"],
            "UNAUTHORIZED"
        );
    }
    let create = "/api/v1/admin/teams".to_string();
    let docs = "/api/v1/docs".to_string();
    assert_eq!(
        api!("GET", "/api/v1/admin/overview", &member_jar, 403)["code"],
        "ADMIN_REQUIRED"
    );
    assert_eq!(
        api!(
            "PATCH",
            format!("/api/v1/admin/users/{DEFAULT_OWNER_ID}"),
            &admin,
            409,
            json!({"isInstanceAdmin":false})
        )["code"],
        "LAST_ADMIN"
    );
    let team = api!(
        "POST",
        create,
        &admin,
        201,
        json!({"name":"Test Team","oidcGroupName":"staff"})
    );
    assert_eq!(team["slug"], "test-team");
    let team = team["id"].as_str().unwrap();
    let path = format!("{create}/{team}");
    for (input, code) in [
        (json!({"name":"Test Team"}), "TEAM_SLUG_CONFLICT"),
        (
            json!({"name":"Other","oidcGroupName":"staff"}),
            "OIDC_GROUP_CONFLICT",
        ),
    ] {
        assert_eq!(api!("POST", create, &admin, 409, input)["code"], code);
    }
    assert!(
        api!("PATCH", path, &admin, 200, json!({"oidcGroupName":null}))["oidcGroupName"].is_null()
    );
    api!("POST", docs, &member_jar, 403, json!({"teamId":team}));
    let members = format!("{path}/members");
    let add = json!({"userId":member.id,"role":"lead"});
    assert_eq!(
        api!("POST", members, &admin, 200, add.clone())["source"],
        "manual"
    );
    for query in ["%25", "_", "%5C"] {
        assert_eq!(
            api!("GET", format!("/api/v1/teams?q={query}"), &admin, 200)["items"],
            json!([])
        );
        assert_eq!(
            api!("GET", format!("/api/v1/admin/users?q={query}"), &admin, 200)["total"],
            0
        );
    }
    for input in [
        json!({"name":"   "}),
        json!({"name":"é".repeat(81)}),
        json!({"description":"x".repeat(501)}),
    ] {
        api!("PATCH", path, &admin, 400, input);
    }
    let users = api!("GET", "/api/v1/admin/users?q=member", &admin, 200);
    assert_eq!(users["items"][0]["teams"][0]["id"], team);
    let doc = api!("POST", docs, &admin, 201, json!({"teamId":team}));
    assert_eq!(doc["teamSlug"], "test-team");
    let doc = doc["id"].as_str().unwrap();
    let grants = format!("{docs}/{doc}/teams");
    assert_eq!(api!("GET", grants, &admin, 200)["items"][0]["role"], "edit");
    assert_eq!(
        api!("GET", format!("{docs}?teamId={team}"), &member_jar, 200)["items"][0]["effectiveRole"],
        "edit"
    );
    assert_eq!(
        api!("GET", format!("{docs}?scope=personal"), &member_jar, 200)["total"],
        0
    );
    api!(
        "POST",
        grants,
        &admin,
        400,
        json!({"teamId":team,"role":"owner"})
    );
    api!(
        "PATCH",
        format!("{grants}/{team}"),
        &admin,
        200,
        json!({"role":"comment"})
    );
    store
        .upsert_doc_member(
            doc.parse().unwrap(),
            member.id,
            Role::View,
            DEFAULT_OWNER_ID,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_doc_member_role(doc.parse().unwrap(), member.id)
            .await
            .unwrap(),
        Some(Role::Comment)
    );
    store
        .remove_doc_member(doc.parse().unwrap(), member.id)
        .await
        .unwrap();
    let personal = api!("POST", docs, &admin, 201, json!({}));
    let personal_id = personal["id"].as_str().unwrap();
    let personal_grants = format!("{docs}/{personal_id}/teams");
    api!(
        "POST",
        personal_grants,
        &admin,
        200,
        json!({"teamId":team,"role":"view"})
    );
    let existing = api!(
        "POST",
        personal_grants,
        &admin,
        200,
        json!({"teamId":team,"role":"edit","ifMissing":true})
    );
    assert_eq!(existing["role"], "view");
    let filtered = api!("GET", format!("{docs}?teamId={team}"), &member_jar, 200);
    assert_eq!(filtered["total"], 2);
    let filtered = api!("GET", format!("{docs}?scope=personal"), &member_jar, 200);
    assert_eq!(filtered["items"][0]["id"], personal_id);
    let empty = api!(
        "POST",
        format!("{docs}/{personal_id}/review-request"),
        &admin,
        400,
        json!({"teamIds":[team]})
    );
    assert_eq!(empty["code"], "INVALID_REVIEWERS");
    api!("DELETE", format!("{personal_grants}/{team}"), &admin, 200);
    let audit=api!("GET",format!("/api/v1/admin/audit-logs?actorUserId={DEFAULT_OWNER_ID}&docId={personal_id}&action=doc.team.remove"),&admin,200);
    assert_eq!(audit["total"], 1);
    let mentions = api!("GET", format!("{docs}/{doc}/mentions?q=Test"), &admin, 200);
    assert_eq!(mentions["teams"][0]["hasDocAccess"], true);
    let comment = api!(
        "POST",
        format!("{docs}/{doc}/comments"),
        &admin,
        201,
        json!({"bodyMd":format!("@[Test](team:{team}) @[Member](user:{})",member.id)})
    );
    assert_eq!(
        comment["comment"]["messages"][0]["mentions"],
        json!([member.id])
    );
    api!(
        "POST",
        format!("{docs}/{doc}/review-request"),
        &admin,
        200,
        json!({"teamIds":[team]})
    );
    round_trip(url, restore, doc, team, member.id).await;

    let (mut peer, _, _) = handshake_ws_auth(addr, doc, &member_jar).await;
    api!("DELETE", format!("{members}/{}", member.id), &admin, 200);
    closed(&mut peer).await;
    api!("POST", members, &admin, 200, add);
    let (mut peer, _, _) = handshake_ws_auth(addr, doc, &member_jar).await;
    let revoked = api!(
        "POST",
        format!("/api/v1/admin/users/{}/revoke-sessions", member.id),
        &admin,
        200
    );
    assert_eq!(revoked["revokedSessions"], 1);
    closed(&mut peer).await;
    let mut user_ids = vec![member.id];
    for n in 0..201 {
        let subject = format!("staff-{n}");
        let user = store
            .upsert_oidc_user(
                "test",
                &subject,
                &format!("{subject}@example.org"),
                &subject,
                None,
                0,
            )
            .await
            .unwrap();
        api!("POST", members, &admin, 200, json!({"userId":user.id}));
        user_ids.push(user.id);
    }
    user_ids.sort_unstable();
    let comment = api!(
        "POST",
        format!("{docs}/{doc}/comments"),
        &admin,
        201,
        json!({"bodyMd":format!("@[Staff](team:{team})")})
    );
    assert_eq!(
        comment["comment"]["messages"][0]["mentions"],
        json!(user_ids[..200])
    );
    let review = api!(
        "POST",
        format!("{docs}/{doc}/review-request"),
        &admin,
        200,
        json!({"teamIds":[team]})
    );
    let mut selected: Vec<_> = review["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reviewerId"].as_str().unwrap().parse::<Uuid>().unwrap())
        .collect();
    selected.sort_unstable();
    assert_eq!(selected, user_ids[..100]);
    api!("DELETE", path, &admin, 200);
    assert!(api!("GET", format!("{docs}/{doc}"), &admin, 200)["teamId"].is_null());
    let (mut peer, _, _) = handshake_ws_auth(addr, doc, &admin).await;
    peer.send_close().await;
    hub.shutdown_all().await.unwrap();
    task.abort();
}
async fn round_trip(source: &str, target: &str, doc: &str, team: &str, user: Uuid) {
    let temp = TempDir::new("teams-backup");
    let archive = temp.path.join("backup.tar.zst");
    for (url, action, flag) in [(source, "backup", "--out"), (target, "restore", "--in")] {
        let config = temp.path.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "[db]\nurl={url:?}\n[storage]\ndata_dir={:?}",
                temp.path.join(action)
            ),
        )
        .unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_paraph"));
        cmd.args([action, flag])
            .arg(&archive)
            .arg("--config")
            .arg(config);
        if action == "restore" {
            cmd.arg("--confirm-empty-target");
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{action}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let store = DbStore::connect(target).await.unwrap();
    let doc = store
        .get_doc_by_id(doc.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.team_id.unwrap().to_string(), team);
    assert_eq!(doc.team_name.as_deref(), Some("Test Team"));
    assert_eq!(
        store.get_doc_member_role(doc.id, user).await.unwrap(),
        Some(Role::Comment)
    );
}

#[tokio::test]
async fn dev_open_access_resolves_admin_requests_to_workspace_owner() {
    let db = EphemeralSqlite::create();
    let store = DbStore::connect(db.url()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = Config::default();
    config.app.public_url = format!("http://{addr}");
    config.auth.dev_open_access = true;
    let (app, hub) = build_app(config, store);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for path in ["/api/v1/admin/overview", "/api/v1/admin/audit-logs"] {
        request(addr, "GET", path, &CookieJar::default(), None, 200).await;
    }
    hub.shutdown_all().await.unwrap();
    server.abort();
}
