mod support;
use paraph_server::rooms::protocol::{MSG_SYNC, SYNC_UPDATE};
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Stdio},
    time::Duration,
};
use support::{
    handshake_ws_auth, http_req_with_headers, CookieJar, EphemeralPostgres, EphemeralSqlite,
};

struct Client {
    addr: SocketAddr,
    token: Option<String>,
}
impl Client {
    async fn request(&self, method: &str, path: &str, body: Option<Value>, expected: u16) -> Value {
        let bearer = self.token.as_ref().map(|v| format!("Bearer {v}"));
        let hdr = bearer
            .as_deref()
            .map(|v| ("Authorization", v))
            .into_iter()
            .collect::<Vec<_>>();
        let res = http_req_with_headers(self.addr, method, path, None, body.as_ref(), &hdr).await;
        assert_eq!(res.status, expected, "{method} {path}: {}", res.text());
        res.json()
    }
    async fn mint(&self, args: Value) -> (Self, String) {
        let v = self
            .request("POST", "/api/v1/tokens", Some(args), 201)
            .await;
        let data = &v["data"];
        let raw = data["rawToken"].as_str().unwrap();
        assert_eq!(raw.len(), 51);
        assert_eq!(data["token"]["tokenPrefix"], raw[..16]);
        (
            Self {
                addr: self.addr,
                token: Some(raw.into()),
            },
            data["token"]["id"].as_str().unwrap().into(),
        )
    }
    async fn rpc(&self, method: &str, params: Value) -> Value {
        self.request(
            "POST",
            "/mcp",
            Some(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})),
            200,
        )
        .await["result"]
            .clone()
    }
    async fn tool(&self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    async fn success(&self, name: &str, args: Value) -> Value {
        let r = self.tool(name, args).await;
        assert!(r.get("structuredContent").is_some(), "{name}: {r}");
        r["structuredContent"].clone()
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_mcp() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_mcp() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}
async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = Config::default();
    cfg.auth.dev_open_access = true;
    cfg.metrics.enabled = true;
    cfg.app.public_url = format!("http://{addr}");
    let reviewer = store
        .upsert_oidc_user(
            "issuer",
            "reviewer",
            "review@example.org",
            "Reviewer",
            None,
            1,
        )
        .await
        .unwrap();
    let session = paraph_server::auth::tokens::generate_session_token();
    store
        .create_session(
            &paraph_server::auth::tokens::sha256_bytes(&session),
            paraph_server::store::DEFAULT_OWNER_ID,
            None,
            None,
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        )
        .await
        .unwrap();
    let mut jar = CookieJar::default();
    jar.absorb_set_cookies(&[format!("paraph_session={session}")]);
    assert_eq!(jar.get("paraph_session"), Some(session.as_str()));
    let mut locked = cfg.clone();
    locked.auth.dev_open_access = false;
    let (protected, protected_hub) = build_app(locked, store.clone());
    use axum::{body::Body, handler::Handler, http::Request, routing::any_service};
    let anonymous = Request::post("/mcp").body(Body::empty()).unwrap();
    let response = any_service(protected).call(anonymous, ()).await;
    assert_eq!(response.status(), 401);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
    protected_hub.shutdown_all().await;
    let (app, hub) = build_app(cfg, store);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let dev = Client { addr, token: None };
    for name in ["caller-a", "caller-b"] {
        dev.tool(name, json!({})).await;
    }
    dev.success("docs_list", json!({})).await;
    let metrics = http_req_with_headers(addr, "GET", "/metrics", None, None, &[])
        .await
        .text();
    for sample in [
        "paraph_mcp_tool_calls_total{tool=\"unknown\",outcome=\"error\"} 2",
        "paraph_mcp_tool_calls_total{tool=\"docs_list\",outcome=\"ok\"} 1",
        "paraph_mcp_requests_total{outcome=\"error\"} 2",
        "paraph_mcp_requests_total{outcome=\"ok\"} 1",
        "paraph_http_requests_total{method=\"POST\",status_class=\"2xx\"} 3",
    ] {
        assert!(metrics.lines().any(|line| line == sample), "{sample}");
    }
    assert!(!metrics.contains("caller-"));
    let bad = Client {
        addr,
        token: Some("invalid".into()),
    };
    assert_eq!(
        bad.request("GET", "/api/v1/docs", None, 401).await["error"]["code"],
        "INVALID_API_TOKEN"
    );
    let unknown = format!("Bearer paraph_tok_{}", "z".repeat(40));
    let rejected = http_req_with_headers(
        addr,
        "GET",
        "/api/v1/docs",
        Some(&mut jar),
        None,
        &[("Authorization", &unknown)],
    )
    .await;
    assert_eq!(rejected.status, 401);
    assert_eq!(rejected.json()["error"]["code"], "INVALID_API_TOKEN");
    let challenge = http_req_with_headers(
        addr,
        "POST",
        "/mcp",
        Some(&mut jar),
        None,
        &[("Authorization", "Basic abc")],
    )
    .await;
    assert_eq!(challenge.status, 401);
    assert_eq!(challenge.header("www-authenticate"), Some("Bearer"));
    let method = support::http_req(addr, "GET", "/mcp", None, None).await;
    assert_eq!(method.status, 405);
    assert_eq!(method.header("allow"), Some("POST"));
    let (expired, expired_id) = dev
        .mint(json!({"name":"expires","roleCeiling":"view","expiresInDays":1}))
        .await;
    let expiry_sql =
        "UPDATE api_tokens SET expires_at='2000-01-01T00:00:00Z' WHERE CAST(id AS TEXT)=$1";
    if url.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(url).await.unwrap();
        sqlx::query(expiry_sql)
            .bind(expired_id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    } else {
        let pool = sqlx::PgPool::connect(url).await.unwrap();
        sqlx::query(expiry_sql)
            .bind(expired_id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }
    assert_eq!(
        expired.request("GET", "/api/v1/tokens", None, 401).await["error"]["code"],
        "INVALID_API_TOKEN"
    );
    let (admin, _) = dev
        .mint(json!({"name":"admin","roleCeiling":"owner","allowAdmin":true}))
        .await;
    for (requested, expected) in [
        ("2024-11-05", "2024-11-05"),
        ("2025-03-26", "2025-03-26"),
        ("other", "2025-03-26"),
    ] {
        assert_eq!(
            admin
                .rpc("initialize", json!({"protocolVersion":requested}))
                .await["protocolVersion"],
            expected
        );
    }
    let authorization = format!("Bearer {}", admin.token.as_deref().unwrap());
    let ping = json!({"jsonrpc":"2.0","method":"ping","id":1});
    let cross_origin = http_req_with_headers(
        addr,
        "POST",
        "/mcp",
        None,
        Some(&ping),
        &[
            ("Authorization", &authorization),
            ("Origin", "https://evil.example"),
        ],
    )
    .await;
    assert_eq!(cross_origin.status, 403);
    for response in [
        json!({"jsonrpc":"2.0","id":4,"result":{}}),
        json!({"jsonrpc":"2.0","id":4,"error":{"code":-32603,"message":"failed"}}),
    ] {
        let reply = http_req_with_headers(
            addr,
            "POST",
            "/mcp",
            None,
            Some(&response),
            &[("Authorization", &authorization)],
        )
        .await;
        assert_eq!(reply.status, 202);
        assert!(reply.as_ref().is_empty());
    }
    let catalog = admin.rpc("tools/list", json!({})).await;
    let tools = catalog["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 31);
    let templates = tools
        .iter()
        .find(|tool| tool["name"] == "templates_list")
        .unwrap();
    assert_eq!(templates["annotations"]["readOnlyHint"], true);
    assert_eq!(
        templates["inputSchema"]["properties"]["teamId"]["format"],
        "uuid"
    );
    let doc = admin
        .success(
            "doc_create",
            json!({"title":"RFC","markdown":"# Scope\n\nFirst paragraph.\n\nSecond paragraph."}),
        )
        .await["id"]
        .clone();
    let other = admin.success("doc_create", json!({})).await["id"].clone();
    let (agent, key) = dev
        .mint(
            json!({"name":" reviewer ","roleCeiling":"suggest","scopeType":"doc","scopeDocId":doc}),
        )
        .await;
    let list = agent.request("GET", "/api/v1/tokens", None, 200).await;
    assert!(!list.to_string().contains(agent.token.as_ref().unwrap()));
    let token_last_used = |list: &Value| {
        list["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["id"] == key)
            .unwrap()["lastUsedAt"]
            .clone()
    };
    let used = token_last_used(&list);
    assert!(used.is_string());
    assert_eq!(
        token_last_used(&agent.request("GET", "/api/v1/tokens", None, 200).await),
        used
    );
    let docs = agent.success("docs_list", json!({})).await;
    assert_eq!(docs["total"], 1);
    assert_eq!(docs["items"][0]["effectiveRole"], "suggest");
    let doc_ws = format!("/api/v1/docs/{}/ws", doc.as_str().unwrap());
    let mut agent_ws = support::RawWsClient::connect_authenticated(
        addr,
        &doc_ws,
        None,
        None,
        agent.token.as_deref(),
    )
    .await
    .unwrap();
    let auth = agent_ws.recv_binary().await;
    assert_eq!(
        serde_json::from_slice::<Value>(&auth[2..]).unwrap()["role"],
        "suggest"
    );
    let other_url = format!("/api/v1/docs/{}", other.as_str().unwrap());
    assert_eq!(
        agent.request("GET", &other_url, None, 403).await["error"]["code"],
        "TOKEN_SCOPE_DENIED"
    );
    assert_eq!(
        agent.tool("doc_read", json!({"docId":other})).await["isError"],
        true
    );
    assert_eq!(
        agent
            .request("POST", "/api/v1/tokens", Some(json!({})), 403)
            .await["error"]["code"],
        "TOKEN_SELF_MINT_FORBIDDEN"
    );
    assert_eq!(
        agent
            .request("GET", "/api/v1/admin/overview", None, 403)
            .await["error"]["code"],
        "ADMIN_REQUIRED"
    );
    assert_eq!(
        agent.tool("audit_logs_list", json!({})).await["isError"],
        true
    );
    admin.success("audit_logs_list", json!({})).await;
    let info = agent.success("doc_read", json!({"docId":doc})).await;
    assert_eq!(info["role"], "suggest");
    assert!(info["markdown"]
        .as_str()
        .unwrap()
        .contains("First paragraph."));
    assert_eq!(
        agent
            .tool(
                "doc_edit_markdown",
                json!({"docId":doc,"mode":"edit","markdown":"Overwrite"})
            )
            .await["isError"],
        true
    );
    assert_eq!(
        agent
            .tool(
                "suggestion_resolve",
                json!({"docId":doc,"action":"accept_all"})
            )
            .await["isError"],
        true
    );
    let (mut ws, _, replica) =
        handshake_ws_auth(addr, doc.as_str().unwrap(), &CookieJar::default()).await;
    agent.success("doc_edit_markdown",json!({"docId":doc,"mode":"suggest","expectedFrontiersHash":info["frontiersHash"],"markdown":"# Scope\n\nFirst proposal.\n\nSecond paragraph."})).await;
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let frame = ws.recv_binary().await;
            if frame.starts_with(&[MSG_SYNC, SYNC_UPDATE]) {
                replica.import(&frame[10..]).unwrap();
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(!paraph_core::extract_open_suggestions(&replica)
        .unwrap()
        .is_empty());
    assert_eq!(agent.tool("doc_patch_section",json!({"docId":doc,"oldText":"Second","newText":"Updated","mode":"suggest","expectedFrontiersHash":info["frontiersHash"]})).await["isError"],true);
    agent
        .success(
            "doc_patch_section",
            json!({"docId":doc,"oldText":"Second","newText":"Updated","mode":"suggest"}),
        )
        .await;
    let uri = format!("paraph://docs/{}/critic", doc.as_str().unwrap());
    assert_eq!(
        agent.rpc("resources/read", json!({"uri":uri})).await["contents"][0]["uri"],
        uri
    );
    assert!(agent.rpc("prompts/get", json!({"name":"write_rfc"})).await["messages"].is_array());
    assert!(
        agent
            .success("suggestions_list", json!({"docId":doc}))
            .await["items"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    admin
        .success(
            "suggestion_resolve",
            json!({"docId":doc,"action":"accept_all"}),
        )
        .await;
    admin
        .success(
            "doc_patch_section",
            json!({"docId":doc,"heading":"Scope","newText":"Replacement body.","mode":"edit"}),
        )
        .await;
    assert_eq!(
        agent.success("doc_outline", json!({"docId":doc})).await["headings"][0]["title"],
        "Scope"
    );
    admin
        .success(
            "doc_update_meta",
            json!({"docId":doc,"title":"Reviewed RFC","tags":["RFC"]}),
        )
        .await;
    let comment = agent
        .success("comment_create", json!({"docId":doc,"bodyMd":"Question"}))
        .await["comment"]["id"]
        .clone();
    agent
        .success(
            "comment_reply",
            json!({"docId":doc,"commentId":comment,"bodyMd":"Answer"}),
        )
        .await;
    agent
        .success(
            "comment_resolve",
            json!({"docId":doc,"commentId":comment,"resolved":true}),
        )
        .await;
    agent
        .success("comments_list", json!({"docId":doc,"status":"resolved"}))
        .await;
    let version = admin.success("version_create", json!({"docId":doc})).await["id"].clone();
    agent
        .success("version_diff", json!({"docId":doc,"fromVersionId":version}))
        .await;
    assert_eq!(
        agent
            .success("versions_list", json!({"docId":doc,"limit":1}))
            .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    admin
        .success(
            "doc_member_upsert",
            json!({"docId":doc,"email":reviewer.email,"role":"comment"}),
        )
        .await;
    admin
        .success("doc_members_list", json!({"docId":doc}))
        .await;
    admin
        .success(
            "review_request",
            json!({"docId":doc,"reviewerIds":[paraph_server::store::DEFAULT_OWNER_ID]}),
        )
        .await;
    admin
        .success("approval_submit", json!({"docId":doc,"status":"approved"}))
        .await;
    agent.success("approvals_list", json!({"docId":doc})).await;
    admin
        .success(
            "share_link_create",
            json!({"docId":doc,"role":"view","requireLogin":false}),
        )
        .await;
    admin
        .success("share_links_list", json!({"docId":doc}))
        .await;
    admin.success("users_search", json!({"q":"review"})).await;
    admin.success("teams_list", json!({})).await;
    admin.success("doc_teams_list", json!({"docId":doc})).await;
    let audit = admin
        .success(
            "audit_logs_list",
            json!({"docId":doc,"action":"doc_edit_markdown"}),
        )
        .await;
    assert_eq!(
        audit["items"][0]["metadata"],
        json!({"tokenId":key,"via":"mcp"})
    );
    let renamed = admin
        .success(
            "doc_update_meta",
            json!({"docId":other,"title":"Archived","trashed":true}),
        )
        .await;
    assert!(renamed["trashedAt"].is_string());
    let path = format!("/api/v1/docs/{}", other.as_str().unwrap());
    let blocked = admin
        .request(
            "PATCH",
            &path,
            Some(json!({"trashed":true,"title":"changed"})),
            410,
        )
        .await;
    assert_eq!(blocked["error"]["code"], "DOC_TRASHED");
    admin
        .request("PATCH", &path, Some(json!({"trashed":true})), 200)
        .await;
    let restored = admin
        .success(
            "doc_update_meta",
            json!({"docId":other,"title":"Restored","trashed":false}),
        )
        .await;
    assert!(restored["trashedAt"].is_null());
    assert_eq!(restored["title"], "Restored");
    admin
        .request("PATCH", &path, Some(json!({"trashed":false})), 200)
        .await;
    for action in ["doc.trash", "doc.restore"] {
        let audit = admin
            .success("audit_logs_list", json!({"docId":other,"action":action}))
            .await;
        assert_eq!(audit["items"].as_array().unwrap().len(), 1);
        assert_eq!(audit["items"][0]["metadata"]["slug"], restored["slug"]);
    }
    let team = dev
        .request(
            "POST",
            "/api/v1/admin/teams",
            Some(json!({"name":"RFC team"})),
            201,
        )
        .await["data"]["id"]
        .clone();
    let (team_agent, _) = dev
        .mint(json!({"name":"team","roleCeiling":"edit","scopeType":"team","scopeTeamId":team}))
        .await;
    let team_doc = team_agent.success("doc_create", json!({})).await;
    assert_eq!(team_doc["teamId"], team);
    let second_team = dev
        .request(
            "POST",
            "/api/v1/admin/teams",
            Some(json!({"name":"Other team"})),
            201,
        )
        .await["data"]["id"]
        .clone();
    let (team_doc_agent,_)=dev.mint(json!({"name":"team doc","roleCeiling":"view","scopeType":"doc","scopeDocId":team_doc["id"]})).await;
    for (client, expected) in [
        (&team_agent, Some(&team)),
        (&team_doc_agent, Some(&team)),
        (&agent, None),
    ] {
        let list = client.request("GET", "/api/v1/teams", None, 200).await;
        let tool = client.success("teams_list", json!({})).await;
        assert_eq!(tool["items"], list["data"]["items"]);
        let ids = tool["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["id"])
            .collect::<Vec<_>>();
        assert_eq!(ids, expected.into_iter().collect::<Vec<_>>());
        for id in [&team, &second_team] {
            let path = format!("/api/v1/teams/{}", id.as_str().unwrap());
            if Some(id) == expected {
                assert_eq!(
                    client.request("GET", &path, None, 200).await["data"]["id"],
                    *id
                );
            } else {
                let error = client.request("GET", &path, None, 403).await;
                assert_eq!(error["error"]["code"], "TOKEN_SCOPE_DENIED");
                assert!(error["error"]["message"].as_str().unwrap().contains("team"));
            }
        }
    }
    assert_eq!(team_agent.success("docs_list", json!({})).await["total"], 1);
    admin
        .success(
            "doc_team_upsert",
            json!({"docId":doc,"teamId":team,"role":"view"}),
        )
        .await;
    assert_eq!(team_agent.success("docs_list", json!({})).await["total"], 2);
    assert_eq!(
        agent.success("teams_list", json!({})).await["items"],
        json!([])
    );
    assert_eq!(
        team_agent.request("GET", &other_url, None, 403).await["error"]["code"],
        "TOKEN_SCOPE_DENIED"
    );
    for suffix in ["", "/", "/mcp", "/mcp/"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_paraph"))
            .arg("mcp")
            .arg("--url")
            .arg(format!("http://{addr}{suffix}"))
            .env("PARAPH_TOKEN", agent.token.as_ref().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b" \n\t\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":7}\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"jsonrpc":"2.0","id":7,"result":{}})
        );
    }
    admin
        .request("DELETE", &format!("/api/v1/admin/tokens/{key}"), None, 200)
        .await;
    assert_eq!(
        agent.request("POST", "/mcp", Some(json!({})), 401).await["error"]["code"],
        "INVALID_API_TOKEN"
    );
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let support::WsFrame::Close(code) = agent_ws.recv_next().await {
                assert_eq!(code, 4401);
                break;
            }
        }
    })
    .await
    .unwrap();
    ws.send_close().await;
    hub.shutdown_all().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_continues_after_http_errors_and_accepts_closed_output() {
    use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/mcp",
        post(|Json(req): Json<Value>| async move {
            if req["method"] == "ping" {
                Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{}})).into_response()
            } else {
                (StatusCode::TEMPORARY_REDIRECT, "sensitive upstream error").into_response()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let start = || {
        Command::new(env!("CARGO_BIN_EXE_paraph"))
            .arg("mcp")
            .env("PARAPH_URL", format!("http://{addr}"))
            .env("PARAPH_TOKEN", "opaque-test-token")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut child = start();
    let mut stdin = child.stdin.take().unwrap();
    for req in [
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","method":"fail","id":"first"}),
        json!({"jsonrpc":"2.0","method":"ping","id":2}),
    ] {
        writeln!(stdin, "{req}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines = String::from_utf8(output.stdout).unwrap();
    let replies = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 2);
    assert_eq!(
        replies[0],
        json!({"jsonrpc":"2.0","id":"first","error":{"code":-32000,"message":"MCP endpoint returned HTTP 307"}})
    );
    assert_eq!(replies[1], json!({"jsonrpc":"2.0","id":2,"result":{}}));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("307"));
    assert!(!stderr.contains("opaque-test-token") && !stderr.contains("sensitive upstream error"));
    let mut closed = start();
    drop(closed.stdout.take());
    writeln!(
        closed.stdin.take().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","method":"ping","id":1})
    )
    .unwrap();
    assert!(closed.wait().unwrap().success());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn metrics_route_and_authentication() {
    use axum::{
        body::{to_bytes, Body},
        handler::Handler,
        http::Request,
        routing::any_service,
    };
    let store = DbStore::connect("sqlite::memory:").await.unwrap();
    for (enabled, token) in [
        (false, None),
        (true, None),
        (true, Some("")),
        (true, Some("scrape-key")),
    ] {
        let mut cfg = Config::default();
        cfg.auth.dev_open_access = true;
        cfg.metrics.enabled = enabled;
        cfg.metrics.bearer_token = token.map(String::from);
        let (app, _) = build_app(cfg, store.clone());
        let service = any_service(app);
        for header in [None, Some("Bearer wrong"), Some("Bearer scrape-key")] {
            let mut req = Request::get("/metrics").header("Cookie", "paraph_session=test");
            if let Some(v) = header {
                req = req.header("Authorization", v);
            }
            let res = service
                .clone()
                .call(req.body(Body::empty()).unwrap(), ())
                .await;
            if !enabled {
                assert_eq!(res.status(), 404);
            } else if token == Some("scrape-key") && header != Some("Bearer scrape-key") {
                assert_eq!(res.status(), 401);
                assert_eq!(res.headers()["www-authenticate"], "Bearer");
            } else {
                assert_eq!(res.status(), 200);
                assert_eq!(
                    res.headers()["content-type"],
                    "text/plain; version=0.0.4; charset=utf-8"
                );
                assert_eq!(res.headers()["cache-control"], "no-store");
                let body = to_bytes(res.into_body(), 100_000).await.unwrap();
                assert!(std::str::from_utf8(&body)
                    .unwrap()
                    .contains("db_backend=\"sqlite\"} 1"));
            }
        }
    }
}
