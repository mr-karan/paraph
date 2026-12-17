pub mod support;
use axum::{
    body::{to_bytes, Body},
    handler::Handler,
    http::Request,
    routing::any_service,
    Router,
};
use paraph_server::{
    auth::tokens::{generate_session_token, sha256_bytes},
    build_app,
    store::DEFAULT_OWNER_ID,
    Config, DbStore,
};
use serde_json::{json, Value};
use support::{EphemeralPostgres, EphemeralSqlite};
use uuid::Uuid;

const PUBLIC_URL: &str = "http://localhost";
const TEMPLATES: &str = "/api/v1/templates";
const DOCS: &str = "/api/v1/docs";

struct Client {
    app: Router,
    header: (&'static str, String),
}

impl Client {
    async fn session(app: &Router, store: &DbStore, user: Uuid) -> Self {
        let token = generate_session_token();
        store
            .create_session(
                &sha256_bytes(&token),
                user,
                None,
                None,
                time::OffsetDateTime::now_utc() + time::Duration::hours(1),
            )
            .await
            .unwrap();
        let cookie = paraph_server::auth::cookies::CookiePolicy::from_public_url(PUBLIC_URL)
            .session_cookie_name();
        Self {
            app: app.clone(),
            header: ("Cookie", format!("{cookie}={token}")),
        }
    }
    async fn request(&self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let r = Request::builder()
            .method(method)
            .uri(path)
            .header(self.header.0, &self.header.1)
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = any_service(self.app.clone()).call(r, ()).await;
        let actual = response.status();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            actual,
            status,
            "{method} {path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }
    async fn token(&self, scope: Value) -> Self {
        let raw = self.request("POST", "/api/v1/tokens", scope, 201).await;
        Self {
            app: self.app.clone(),
            header: (
                "Authorization",
                format!("Bearer {}", raw["data"]["rawToken"].as_str().unwrap()),
            ),
        }
    }
    async fn tool(&self, name: &str, args: Value) -> Value {
        self.request("POST","/mcp",json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":args}}),200).await["result"].clone()
    }
}

#[tokio::test]
async fn sqlite_templates() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}
#[tokio::test]
async fn postgres_templates() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}

async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let mut cfg = Config::default();
    cfg.app.public_url = PUBLIC_URL.into();
    cfg.auth.dev_open_access = false;
    let (app, hub) = build_app(cfg, store.clone());
    let alice = store
        .upsert_oidc_user("issuer", "alice", "alice@example.org", "Alice", None, 1)
        .await
        .unwrap();
    let member = Client::session(&app, &store, alice.id).await;
    let owner = Client::session(&app, &store, DEFAULT_OWNER_ID).await;
    let anonymous = Client {
        app: app.clone(),
        header: ("Cookie", "paraph_cap_fake=cap_unused".into()),
    };
    anonymous.request("GET", TEMPLATES, Value::Null, 401).await;
    let capability = Client {
        app: app.clone(),
        header: (
            "Cookie",
            format!(
                "paraph_cap_{}={}",
                Uuid::now_v7(),
                paraph_server::auth::tokens::generate_cap_grant_token()
            ),
        ),
    };
    assert_eq!(
        capability.request("GET", TEMPLATES, Value::Null, 403).await["error"]["code"],
        "TOKEN_SCOPE_DENIED"
    );
    let builtins = member.request("GET", TEMPLATES, Value::Null, 200).await;
    let items = builtins["data"]["items"].as_array().unwrap();
    let ids: Vec<_> = items.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "builtin:blank",
            "builtin:rfc",
            "builtin:adr",
            "builtin:meeting-notes",
            "builtin:postmortem"
        ]
    );
    for t in items {
        assert_eq!(t["builtin"], true);
        assert!(t["createdBy"].is_null());
        assert!(t["bodyMd"].as_str().unwrap().is_ascii());
    }
    let builtin = format!("{TEMPLATES}/builtin:adr");
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            owner.request(method, &builtin, json!({}), 403).await["error"]["code"],
            "TEMPLATE_BUILTIN"
        );
    }
    member
        .request(
            "POST",
            TEMPLATES,
            json!({"name":"x","bodyMd":"","unknown":1}),
            422,
        )
        .await;
    for invalid in [
        json!({"name":" ","bodyMd":""}),
        json!({"name":"x","bodyMd":"a".repeat(262145)}),
        json!({"name":"x","bodyMd":"","category":" "}),
    ] {
        member.request("POST", TEMPLATES, invalid, 400).await;
    }
    let team = owner
        .request(
            "POST",
            "/api/v1/admin/teams",
            json!({"name":"Reviewers"}),
            201,
        )
        .await["data"]["id"]
        .clone();
    let filtered = format!("{TEMPLATES}?teamId={}", team.as_str().unwrap());
    member.request("GET", &filtered, Value::Null, 403).await;
    let custom = json!({"name":" Design ","category":" SPECS ","description":" Notes ","bodyMd":"# Accepted","teamId":team});
    member.request("POST", TEMPLATES, custom.clone(), 403).await;
    let private = owner.request("POST", TEMPLATES, custom, 201).await["data"]["template"].clone();
    assert_eq!(private["name"], "Design");
    assert_eq!(private["category"], "specs");
    assert_eq!(private["description"], "Notes");
    assert_eq!(private["teamName"], "Reviewers");
    member
        .request("POST", DOCS, json!({"templateId":private["id"]}), 404)
        .await;
    let personal = owner
        .request(
            "POST",
            TEMPLATES,
            json!({"name":"Workspace","bodyMd":"# Public"}),
            201,
        )
        .await["data"]["template"]
        .clone();
    assert!(personal["teamId"].is_null());
    assert_eq!(personal["category"], "custom");
    let path = format!("{TEMPLATES}/{}", personal["id"].as_str().unwrap());
    assert_eq!(
        member.request("GET", TEMPLATES, Value::Null, 200).await["data"]["items"][5],
        personal
    );
    for method in ["PATCH", "DELETE"] {
        member
            .request(method, &path, json!({"name":"renamed"}), 403)
            .await;
    }
    assert_eq!(
        owner
            .request("PATCH", &path, json!({"name":"Renamed"}), 200)
            .await["data"]["template"]["bodyMd"],
        "# Public"
    );
    assert_eq!(
        owner.request("GET", &filtered, Value::Null, 200).await["data"]["items"][5],
        private
    );
    owner
        .request(
            "POST",
            &format!("/api/v1/admin/teams/{}/members", team.as_str().unwrap()),
            json!({"userId":alice.id,"role":"member"}),
            200,
        )
        .await;
    let scoped = member
        .token(json!({"name":"team","scopeType":"team","scopeTeamId":team,"roleCeiling":"edit"}))
        .await;
    let listed = scoped.tool("templates_list", json!({"teamId":team})).await;
    assert_eq!(
        listed["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        6,
        "{listed}"
    );
    assert_eq!(listed["structuredContent"]["items"][5], private);
    scoped
        .request("POST", DOCS, json!({"templateId":personal["id"]}), 404)
        .await;
    assert_eq!(
        scoped
            .request("POST", TEMPLATES, json!({"name":"Scoped","bodyMd":""}), 201)
            .await["data"]["template"]["teamId"],
        team
    );
    scoped
        .request(
            "GET",
            &format!("{TEMPLATES}?teamId={}", Uuid::now_v7()),
            Value::Null,
            403,
        )
        .await;
    let created = scoped
        .tool(
            "doc_create",
            json!({"templateId":private["id"],"title":" "}),
        )
        .await;
    let doc = &created["structuredContent"];
    assert_eq!(doc["title"], "Design", "{created}");
    let doc_path = format!("{DOCS}/{}", doc["id"].as_str().unwrap());
    let viewer = store
        .upsert_oidc_user("issuer", "viewer", "viewer@example.org", "Viewer", None, 2)
        .await
        .unwrap();
    let reader = Client::session(&app, &store, viewer.id).await;
    let save = format!("{doc_path}/save-template");
    reader
        .request("POST", &save, json!({"name":"Copy"}), 403)
        .await;
    store
        .upsert_doc_member(
            doc["id"].as_str().unwrap().parse().unwrap(),
            viewer.id,
            paraph_core::Role::View,
            alice.id,
        )
        .await
        .unwrap();
    let baseline = reader
        .request("POST", &save, json!({"name":"Copy"}), 201)
        .await;
    assert_eq!(
        baseline["data"]["template"]["bodyMd"]
            .as_str()
            .unwrap()
            .trim(),
        "# Accepted"
    );
    let reader_token = reader
        .token(json!({"name":"view","roleCeiling":"view"}))
        .await;
    reader_token
        .request("POST", &save, json!({"name":"Copy"}), 403)
        .await;
    let doc_scoped = member
        .token(json!({"name":"doc","scopeType":"doc","scopeDocId":doc["id"],"roleCeiling":"edit"}))
        .await;
    assert_eq!(
        doc_scoped.request("GET", TEMPLATES, Value::Null, 403).await["error"]["code"],
        "TOKEN_SCOPE_DENIED"
    );
    assert_eq!(
        doc_scoped.tool("templates_list", json!({})).await["isError"],
        true
    );
    doc_scoped
        .request(
            "POST",
            &format!("{doc_path}/save-template"),
            json!({"name":"Copy"}),
            403,
        )
        .await;
    assert_eq!(
        member
            .request(
                "POST",
                DOCS,
                json!({"templateId":"builtin:rfc","markdown":" "}),
                400
            )
            .await["error"]["code"],
        "INVALID_INPUT"
    );
    assert_eq!(
        member
            .request("POST", DOCS, json!({"templateId":"missing"}), 404)
            .await["error"]["code"],
        "TEMPLATE_NOT_FOUND"
    );
    assert_eq!(
        member
            .request(
                "POST",
                DOCS,
                json!({"templateId":"builtin:rfc","markdown":""}),
                201
            )
            .await["data"]["title"],
        "RFC / Technical spec"
    );
    assert_eq!(
        member
            .request(
                "POST",
                DOCS,
                json!({"templateId":"builtin:blank","title":" "}),
                201
            )
            .await["data"]["title"],
        "Untitled"
    );
    let import = format!("{doc_path}/import-markdown");
    member
        .request(
            "POST",
            &import,
            json!({"mode":"edit","markdown":"# Current baseline"}),
            200,
        )
        .await;
    member
        .request(
            "POST",
            &import,
            json!({"mode":"suggest","markdown":"# Proposed replacement"}),
            200,
        )
        .await;
    let saved = member
        .request(
            "POST",
            &format!("{doc_path}/save-template"),
            json!({"name":"Copy"}),
            201,
        )
        .await;
    assert_eq!(
        saved["data"]["template"]["bodyMd"].as_str().unwrap().trim(),
        "# Current baseline"
    );
    assert_eq!(
        owner.request("DELETE", &path, Value::Null, 200).await["data"]["deleted"],
        true
    );
    member
        .request("POST", DOCS, json!({"templateId":personal["id"]}), 404)
        .await;
    let audit = store.list_audit_logs(&Default::default()).await.unwrap();
    for action in ["template.created", "template.updated", "template.deleted"] {
        assert!(audit.items.iter().any(|entry| entry.action == action
            && entry.metadata["templateId"] == personal["id"]
            && entry.actor_user_id == Some(DEFAULT_OWNER_ID)));
    }
    assert!(
        audit
            .items
            .iter()
            .any(|entry| entry.action == "doc.create"
                && entry.metadata["templateId"] == private["id"])
    );
    hub.shutdown_all().await.unwrap();
}
