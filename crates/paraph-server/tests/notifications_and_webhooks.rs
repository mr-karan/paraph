pub mod support;
use axum::{http::HeaderMap, routing::post, Router};
use openidconnect::reqwest::{Client, Method};
use paraph_core::Role;
use paraph_server::{
    api::serve_until_shutdown,
    auth::{
        cookies::CookiePolicy,
        tokens::{generate_session_token, sha256_bytes},
    },
    build_app,
    store::{CreateDocInput, DEFAULT_OWNER_ID},
    Config, DbStore,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, time::Duration};
use support::{EphemeralPostgres, EphemeralSqlite};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;

struct Server {
    url: String,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), paraph_server::ServerError>>,
}
impl Server {
    async fn start(
        store: &DbStore,
        private: bool,
        dev: bool,
        smtp: Option<paraph_server::config::SmtpConfig>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = Config {
            smtp: smtp.unwrap_or_default(),
            ..Default::default()
        };
        cfg.auth.dev_open_access = dev;
        cfg.webhooks.allow_private_ips = private;
        cfg.app.public_url = url.clone();
        let (app, hub) = build_app(cfg, store.clone());
        let (stop, rx) = oneshot::channel();
        let task = tokio::spawn(serve_until_shutdown(listener, app, hub, async {
            rx.await.unwrap()
        }));
        Self { url, stop, task }
    }
    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
async fn cookie(store: &DbStore, url: &str, uid: Uuid) -> String {
    let raw = generate_session_token();
    store
        .create_session(
            &sha256_bytes(&raw),
            uid,
            None,
            None,
            time::OffsetDateTime::now_utc() + time::Duration::days(1),
        )
        .await
        .unwrap();
    format!(
        "{}={raw}",
        CookiePolicy::from_public_url(url).session_cookie_name()
    )
}
async fn api(
    server: &Server,
    path: &str,
    method: Method,
    auth: &str,
    body: Value,
    status: u16,
) -> Value {
    let mut r = Client::new().request(method, format!("{}{path}", server.url));
    if auth.starts_with("Bearer ") {
        r = r.header("authorization", auth)
    } else if !auth.is_empty() {
        r = r.header("cookie", auth)
    }
    if !body.is_null() {
        r = r
            .header("content-type", "application/json")
            .body(body.to_string())
    }
    let res = r.send().await.unwrap();
    let actual = res.status().as_u16();
    let text = res.text().await.unwrap();
    assert_eq!(actual, status, "{path}: {text}");
    serde_json::from_str(&text).unwrap()
}
#[tokio::test]
async fn sqlite_delivery() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}
#[tokio::test]
async fn postgres_delivery() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}
async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let s = Server::start(&store, false, false, None).await;
    let owner = cookie(&store, &s.url, DEFAULT_OWNER_ID).await;
    let editor = store
        .upsert_oidc_user("tests", "editor", "editor@example.org", "Editor", None, 0)
        .await
        .unwrap()
        .id;
    let member = cookie(&store, &s.url, editor).await;
    let doc = store.create_doc(CreateDocInput::default()).await.unwrap();
    store
        .upsert_doc_member(doc.id, editor, Role::Edit, DEFAULT_OWNER_ID)
        .await
        .unwrap();
    let inbox = "/api/v1/notifications";
    let hooks = "/api/v1/admin/webhooks";
    api(&s, inbox, Method::GET, "", Value::Null, 401).await;
    api(&s, hooks, Method::GET, "", Value::Null, 401).await;
    assert_eq!(
        api(&s, hooks, Method::GET, &member, Value::Null, 403).await["error"]["code"],
        "ADMIN_REQUIRED"
    );
    let team = api(
        &s,
        "/api/v1/admin/teams",
        Method::POST,
        &owner,
        json!({"name":"Reviewers"}),
        201,
    )
    .await;
    let team = team["data"]["id"].as_str().unwrap();
    api(
        &s,
        &format!("/api/v1/admin/teams/{team}/members"),
        Method::POST,
        &owner,
        json!({"userId":editor,"role":"member"}),
        200,
    )
    .await;
    let outsider = store
        .upsert_oidc_user(
            "tests",
            "outsider",
            "outsider@example.org",
            "Outsider",
            None,
            0,
        )
        .await
        .unwrap()
        .id;
    api(
        &s,
        &format!("/api/v1/admin/teams/{team}/members"),
        Method::POST,
        &owner,
        json!({"userId":outsider,"role":"member"}),
        200,
    )
    .await;
    let outsider_cookie = cookie(&store, &s.url, outsider).await;
    let mcp_token = api(
        &s,
        "/api/v1/tokens",
        Method::POST,
        &owner,
        json!({"name":"agent","roleCeiling":"edit","scopeType":"doc","scopeDocId":doc.id}),
        201,
    )
    .await;
    let bearer = format!("Bearer {}", mcp_token["data"]["rawToken"].as_str().unwrap());
    assert_eq!(
        api(&s, inbox, Method::GET, &bearer, Value::Null, 403).await["error"]["code"],
        "TOKEN_SCOPE_DENIED"
    );
    let mut stream = Client::new()
        .get(format!("{}{inbox}/stream", s.url))
        .header("cookie", &member)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.headers()["content-type"], "text/event-stream");
    // Invalidate two other streams for the same user before publishing.
    let signed_out = cookie(&store, &s.url, editor).await;
    let mut logged_out_stream = Client::new()
        .get(format!("{}{inbox}/stream", s.url))
        .header("cookie", &signed_out)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    api(
        &s,
        "/api/v1/auth/logout",
        Method::POST,
        &signed_out,
        Value::Null,
        200,
    )
    .await;
    let token = api(
        &s,
        "/api/v1/tokens",
        Method::POST,
        &member,
        json!({"name":"inbox","roleCeiling":"edit"}),
        201,
    )
    .await;
    let mut revoked_stream = Client::new()
        .get(format!("{}{inbox}/stream", s.url))
        .bearer_auth(token["data"]["rawToken"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let key = token["data"]["token"]["id"].as_str().unwrap();
    api(
        &s,
        &format!("/api/v1/tokens/{key}"),
        Method::DELETE,
        &member,
        Value::Null,
        200,
    )
    .await;

    let base = format!("/api/v1/docs/{}", doc.id);
    let comment = api(
        &s,
        &format!("{base}/comments"),
        Method::POST,
        &owner,
        json!({"bodyMd":format!("Hi @[Reviewers](team:{team}) @[Editor](user:{editor}) @[Owner](user:{DEFAULT_OWNER_ID})")}),
        201,
    )
    .await;
    let thread = comment["data"]["comment"]["id"].as_str().unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), stream.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for closed in [&mut logged_out_stream, &mut revoked_stream] {
        let chunk = tokio::time::timeout(Duration::from_secs(2), closed.chunk())
            .await
            .unwrap()
            .unwrap();
        assert!(chunk.is_none(), "notification delivered after revocation");
    }
    let text = std::str::from_utf8(&event).unwrap();
    assert!(
        text.contains("event: notification") && text.contains(thread),
        "{text}"
    );
    api(
        &s,
        &format!("{base}/comments/{thread}/messages"),
        Method::POST,
        &member,
        json!({"bodyMd":"reply"}),
        201,
    )
    .await;
    api(
        &s,
        &format!("{base}/comments/{thread}/messages"),
        Method::POST,
        &member,
        json!({"bodyMd":format!("ping @[Owner](user:{DEFAULT_OWNER_ID})")}),
        201,
    )
    .await;
    let review = api(
        &s,
        &format!("{base}/review-request"),
        Method::POST,
        &owner,
        json!({"teamIds":[team],"reviewerIds":[editor]}),
        200,
    )
    .await;
    api(
        &s,
        &format!("{base}/approvals"),
        Method::POST,
        &member,
        json!({"status":"approved","expectedFrontiersHash":review["data"]["frontiersHash"]}),
        200,
    )
    .await;
    let rpc=api(&s,"/mcp",Method::POST,&bearer,json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"doc_edit_markdown","arguments":{"docId":doc.id,"mode":"suggest","markdown":"new draft"}}}),200).await;
    assert!(rpc["result"]["structuredContent"].is_object(), "{rpc}");
    for (who, kinds) in [
        (
            &owner,
            vec![
                "agent_suggestion",
                "doc_approved",
                "mention",
                "comment_reply",
            ],
        ),
        (
            &member,
            vec!["agent_suggestion", "review_requested", "mention"],
        ),
    ] {
        let page = api(&s, inbox, Method::GET, who, Value::Null, 200).await;
        let items = page["data"]["items"].as_array().unwrap();
        assert_eq!(page["data"]["unreadCount"], kinds.len());
        assert_eq!(
            items
                .iter()
                .map(|n| n["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            kinds
        );
        assert_eq!(items[0]["actorTokenId"], mcp_token["data"]["token"]["id"]);
    }
    assert_eq!(
        api(&s, inbox, Method::GET, &outsider_cookie, Value::Null, 200).await["data"]["total"],
        0
    );
    let first = api(
        &s,
        &format!("{inbox}?unreadOnly=true&limit=1&offset=1"),
        Method::GET,
        &member,
        Value::Null,
        200,
    )
    .await;
    let id = first["data"]["items"][0]["id"].as_str().unwrap();
    let read = format!("{inbox}/{id}/read");
    api(&s, &read, Method::POST, &owner, Value::Null, 404).await;
    assert_eq!(
        api(&s, &read, Method::POST, &member, Value::Null, 200).await["data"]["unreadCount"],
        2
    );
    assert_eq!(
        api(
            &s,
            &format!("{inbox}/read-all"),
            Method::POST,
            &member,
            Value::Null,
            200
        )
        .await["data"]["markedCount"],
        2
    );
    assert_eq!(
        api(
            &s,
            &format!("{inbox}/unread-count"),
            Method::GET,
            &owner,
            Value::Null,
            200
        )
        .await["data"]["unreadCount"],
        4
    );
    let (addr, mut captures, mock) = sink().await;
    let created = api(
        &s, hooks, Method::POST, &owner,
        json!({"name":"  sink  ","url":format!("http://{addr}"),"format":"generic","events":["mention","mention"]}),
        201,
    ).await;
    let hook = &created["data"]["webhook"];
    assert_eq!(hook["name"], "sink");
    assert_eq!(hook["events"], json!(["mention"]));
    assert_eq!(hook.as_object().unwrap().len(), 11);
    let key = hook["id"].as_str().unwrap();
    let secret = created["data"]["signingSecret"].as_str().unwrap();
    assert!(secret.starts_with("whsec_") && secret.len() == 70);
    let path = format!("{hooks}/{key}");
    assert_eq!(
        api(
            &s,
            &path,
            Method::PATCH,
            &owner,
            json!({"url":format!("http://{addr}/{}","a".repeat(2048))}),
            400
        )
        .await["error"]["code"],
        "INVALID_WEBHOOK"
    );
    let test = format!("{path}/test");
    assert_eq!(
        api(&s, &test, Method::POST, &owner, Value::Null, 200).await["data"]["error"],
        "private address is prohibited"
    );
    s.stop().await;
    let (smtp, mail) = mailbox().await;
    let s = Server::start(&store, true, true, Some(smtp)).await;
    assert_eq!(
        api(&s, hooks, Method::GET, "", Value::Null, 200).await["data"]["smtpEnabled"],
        true
    );
    for format in ["generic", "slack", "discord"] {
        api(&s, &path, Method::PATCH, "", json!({"format":format}), 200).await;
        let tested = api(&s, &test, Method::POST, "", Value::Null, 200).await;
        assert_eq!(tested["data"]["ok"], true, "{tested}");
        let (headers, raw) = captures.recv().await.unwrap();
        let body: Value = serde_json::from_str(&raw).unwrap();
        match format {
            "generic" => assert!(body["url"].is_string()),
            "slack" => assert!(body["blocks"].is_array()),
            _ => assert!(body["embeds"].is_array()),
        };
        assert_eq!(headers["x-paraph-event"], "mention");
        assert!(headers["x-paraph-delivery"]
            .to_str()
            .unwrap()
            .parse::<Uuid>()
            .is_ok());
        let ts = headers["x-paraph-timestamp"].to_str().unwrap();
        let mut key = [0u8; 64];
        key[..32].copy_from_slice(&Sha256::digest(secret));
        let inner = Sha256::new()
            .chain_update(key.map(|b| b ^ 54))
            .chain_update(format!("{ts}.{raw}"))
            .finalize();
        let expected = Sha256::new()
            .chain_update(key.map(|b| b ^ 92))
            .chain_update(inner)
            .finalize();
        assert_eq!(
            headers["x-paraph-signature-256"],
            format!("sha256={expected:x}")
        );
    }
    api(
        &s,
        &format!("{base}/comments"),
        Method::POST,
        &owner,
        json!({"bodyMd":format!("@[Editor](user:{editor})")}),
        201,
    )
    .await;
    let (headers, _) = tokio::time::timeout(Duration::from_secs(2), captures.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(headers["x-paraph-event"], "mention");
    let recipient = tokio::time::timeout(Duration::from_secs(2), mail)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recipient, "RCPT TO:<editor@example.org>\r\n");
    api(&s, &path, Method::DELETE, "", Value::Null, 200).await;
    s.stop().await;
    mock.abort();
    let _ = mock.await;
}
async fn sink() -> (
    SocketAddr,
    mpsc::Receiver<(HeaderMap, String)>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel(4);
    let app = Router::new().route(
        "/",
        post(move |headers: HeaderMap, body: String| async move {
            tx.send((headers, body)).await.unwrap();
            "delivered"
        }),
    );
    (
        addr,
        rx,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

async fn mailbox() -> (
    paraph_server::config::SmtpConfig,
    tokio::task::JoinHandle<String>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = paraph_server::config::SmtpConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        from: "paraph@example.org".into(),
        tls_mode: paraph_server::config::TlsMode::None,
        ..Default::default()
    };
    let task = tokio::spawn(async move {
        let mut conn = BufReader::new(listener.accept().await.unwrap().0);
        conn.write_all(b"220 welcome\r\n").await.unwrap();
        let mut recipient = String::new();
        loop {
            let mut line = String::new();
            assert!(conn.read_line(&mut line).await.unwrap() > 0);
            let response = if line.starts_with("EHLO") || line.starts_with("MAIL FROM") {
                "250 OK"
            } else if line.starts_with("RCPT TO") {
                recipient = line;
                "250 OK"
            } else if line == "DATA\r\n" {
                "354 data"
            } else if line == ".\r\n" {
                "250 queued"
            } else if line == "QUIT\r\n" {
                conn.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else {
                continue;
            };
            conn.write_all(format!("{response}\r\n").as_bytes())
                .await
                .unwrap();
        }
        recipient
    });
    (cfg, task)
}
