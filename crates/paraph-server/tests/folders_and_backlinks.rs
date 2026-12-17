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
use std::path::Path;

use support::{EphemeralPostgres, EphemeralSqlite};
use uuid::Uuid;

const PUBLIC_URL: &str = "http://localhost";
const FOLDERS: &str = "/api/v1/folders";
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
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(self.header.0, &self.header.1)
            .header("Content-Type", "application/json")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let response = any_service(self.app.clone()).call(request, ()).await;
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
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    async fn get(&self, path: &str) -> Value {
        self.request("GET", path, Value::Null, 200).await["data"].clone()
    }

    async fn error(&self, method: &str, path: &str, body: Value, status: u16) -> String {
        self.request(method, path, body, status).await["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn folder(&self, body: Value) -> String {
        id(&self.request("POST", FOLDERS, body, 201).await["data"])
    }

    async fn doc(&self, body: Value) -> Value {
        self.request("POST", DOCS, body, 201).await["data"].clone()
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
        let body = json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{"name":name,"arguments":args}});
        let result = self.request("POST", "/mcp", body, 200).await["result"].clone();
        assert_ne!(result["isError"], true, "{name}: {result}");
        result["structuredContent"].clone()
    }
}

fn id(value: &Value) -> String {
    value["id"].as_str().unwrap().to_owned()
}

fn ids(items: &Value) -> Vec<String> {
    let mut ids: Vec<_> = items["items"].as_array().unwrap().iter().map(id).collect();
    ids.sort();
    ids
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

#[tokio::test]
async fn sqlite_folders_and_backlinks() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}

#[tokio::test]
async fn postgres_folders_and_backlinks() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}

async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let mut cfg = Config::default();
    cfg.app.public_url = PUBLIC_URL.into();
    cfg.auth.dev_open_access = false;
    let (app, hub) = build_app(cfg, store.clone());
    let user = |name: &'static str| {
        let store = store.clone();
        async move {
            store
                .upsert_oidc_user(
                    "issuer",
                    name,
                    &format!("{name}@example.org"),
                    name,
                    None,
                    1,
                )
                .await
                .unwrap()
        }
    };
    let (alice_user, bob_user) = (user("alice").await, user("bob").await);
    let alice = Client::session(&app, &store, alice_user.id).await;
    let bob = Client::session(&app, &store, bob_user.id).await;
    let owner = Client::session(&app, &store, DEFAULT_OWNER_ID).await;

    nesting(&alice).await;
    let team = isolation(&owner, &alice, &bob, alice_user.id).await;
    filing(&alice, &bob, &team).await;
    backlinks(&alice, &bob, bob_user.id).await;
    paging(&alice, &bob, bob_user.id).await;

    hub.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn sqlite_upgrade_indexes_existing_links() {
    let db = EphemeralSqlite::create();
    upgrade(db.url()).await;
}

#[tokio::test]
async fn postgres_upgrade_indexes_existing_links() {
    let db = EphemeralPostgres::start();
    upgrade(db.url()).await;
}

/// A database created before migration 0008 gets its existing links indexed on upgrade.
async fn upgrade(url: &str) {
    let postgres = url.starts_with("postgres");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(if postgres {
        "migrations/postgres"
    } else {
        "migrations/sqlite"
    });
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < 8)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    let (owner, target, linked, path, trashed) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let docs = [
        (target, "target", "Target", None),
        (linked, "linked", "See [[target]].", None),
        (path, "path", "Read [it](/d/target#top).", None),
        (
            trashed,
            "trashed",
            "[[target]]",
            Some("2026-01-01T00:00:00.000000Z"),
        ),
    ];
    if postgres {
        let pool = sqlx::PgPool::connect(url).await.unwrap();
        migrator.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, email, display_name) VALUES ($1, 'u@example.org', 'U')",
        )
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
        for (id, slug, markdown, trashed_at) in docs {
            sqlx::query("INSERT INTO docs (id, slug, title, owner_id, content_md, trashed_at) VALUES ($1, $2, $2, $3, $4, $5::timestamptz)")
                .bind(id).bind(slug).bind(owner).bind(markdown).bind(trashed_at)
                .execute(&pool).await.unwrap();
        }
        pool.close().await;
    } else {
        let options = url
            .parse::<sqlx::sqlite::SqliteConnectOptions>()
            .unwrap()
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        migrator.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, email, display_name) VALUES (?1, 'u@example.org', 'U')",
        )
        .bind(owner.to_string())
        .execute(&pool)
        .await
        .unwrap();
        for (id, slug, markdown, trashed_at) in docs {
            sqlx::query("INSERT INTO docs (id, slug, title, owner_id, content_md, trashed_at) VALUES (?1, ?2, ?2, ?3, ?4, ?5)")
                .bind(id.to_string()).bind(slug).bind(owner.to_string()).bind(markdown).bind(trashed_at)
                .execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let store = DbStore::connect(url).await.unwrap();
    let mut cfg = Config::default();
    cfg.app.public_url = PUBLIC_URL.into();
    let (app, hub) = build_app(cfg, store.clone());
    let client = Client::session(&app, &store, owner).await;
    let expected = sorted(vec![linked.to_string(), path.to_string()]);
    assert_eq!(
        ids(&client.get(&format!("{DOCS}/{target}/backlinks")).await),
        expected
    );
    hub.shutdown_all().await.unwrap();
    assert_eq!(index_state(url).await, (1, 2));

    // A backfill that never recorded its marker runs again on the next start.
    raw(url, "DELETE FROM backfill_markers").await;
    raw(url, "DELETE FROM doc_links").await;
    assert_eq!(index_state(url).await, (0, 0));
    store.close().await;
    let store = DbStore::connect(url).await.unwrap();
    assert_eq!(index_state(url).await, (1, 2));
    store.close().await;
}

async fn raw(url: &str, sql: &str) {
    if url.starts_with("postgres") {
        let pool = sqlx::PgPool::connect(url).await.unwrap();
        sqlx::query(sql).execute(&pool).await.unwrap();
        pool.close().await;
    } else {
        let pool = sqlx::SqlitePool::connect(url).await.unwrap();
        sqlx::query(sql).execute(&pool).await.unwrap();
        pool.close().await;
    }
}

/// Recorded `doc_links_v1` markers and indexed links.
async fn index_state(url: &str) -> (i64, i64) {
    let sql = "SELECT (SELECT COUNT(*) FROM backfill_markers WHERE name = 'doc_links_v1'), (SELECT COUNT(*) FROM doc_links)";
    if url.starts_with("postgres") {
        let pool = sqlx::PgPool::connect(url).await.unwrap();
        let row = sqlx::query_as(sql).fetch_one(&pool).await.unwrap();
        pool.close().await;
        row
    } else {
        let pool = sqlx::SqlitePool::connect(url).await.unwrap();
        let row = sqlx::query_as(sql).fetch_one(&pool).await.unwrap();
        pool.close().await;
        row
    }
}

/// Depth limit, cycle rejection, and omitted versus null `parentId`.
async fn nesting(alice: &Client) {
    let mut chain = vec![alice.folder(json!({"name":" L1 "})).await];
    for level in 2..=8 {
        let parent = chain.last().unwrap().clone();
        chain.push(
            alice
                .folder(json!({"name":format!("L{level}"),"parentId":parent}))
                .await,
        );
    }
    let deepest = chain[7].clone();
    assert_eq!(
        alice
            .error(
                "POST",
                FOLDERS,
                json!({"name":"L9","parentId":deepest}),
                400
            )
            .await,
        "FOLDER_DEPTH_EXCEEDED"
    );
    for name in [" ", &"x".repeat(121)] {
        assert_eq!(
            alice
                .error("POST", FOLDERS, json!({"name":name}), 400)
                .await,
            "INVALID_FOLDER_NAME"
        );
    }
    let l1 = format!("{FOLDERS}/{}", chain[0]);
    for target in [&chain[0], &chain[2]] {
        assert_eq!(
            alice
                .error("PATCH", &l1, json!({"parentId":target}), 400)
                .await,
            "FOLDER_CYCLE"
        );
    }
    let other = alice.folder(json!({"name":"Other"})).await;
    alice
        .folder(json!({"name":"Other child","parentId":other}))
        .await;
    let other_path = format!("{FOLDERS}/{other}");
    assert_eq!(
        alice
            .error("PATCH", &other_path, json!({"parentId":chain[6]}), 400)
            .await,
        "FOLDER_DEPTH_EXCEEDED"
    );
    let moved = alice
        .request("PATCH", &other_path, json!({"parentId":chain[5]}), 200)
        .await["data"]
        .clone();
    assert_eq!(moved["parentId"], json!(chain[5]));
    let renamed = alice
        .request("PATCH", &other_path, json!({"name":"Renamed"}), 200)
        .await["data"]
        .clone();
    assert_eq!(renamed["name"], "Renamed");
    assert_eq!(
        renamed["parentId"],
        json!(chain[5]),
        "omitted parentId keeps the parent"
    );
    let root = alice
        .request("PATCH", &other_path, json!({"parentId":null}), 200)
        .await["data"]
        .clone();
    assert!(root["parentId"].is_null());
    alice.request("DELETE", &other_path, Value::Null, 200).await;
    alice.request("DELETE", &l1, Value::Null, 200).await;
    assert_eq!(alice.get(FOLDERS).await["items"], json!([]));
}

/// Personal folders stay private; team folders follow team membership.
async fn isolation(owner: &Client, alice: &Client, bob: &Client, alice_id: Uuid) -> String {
    let private = alice.folder(json!({"name":"Private"})).await;
    let private_path = format!("{FOLDERS}/{private}");
    assert_eq!(bob.get(FOLDERS).await["items"], json!([]));
    assert_eq!(
        bob.get(&format!("{FOLDERS}?scope=personal")).await["items"],
        json!([])
    );
    assert_eq!(
        bob.error("PATCH", &private_path, json!({"name":"x"}), 404)
            .await,
        "FOLDER_NOT_FOUND"
    );
    assert_eq!(
        bob.error("DELETE", &private_path, Value::Null, 404).await,
        "FOLDER_NOT_FOUND"
    );
    assert_eq!(
        bob.error("POST", FOLDERS, json!({"name":"x","parentId":private}), 404)
            .await,
        "FOLDER_NOT_FOUND"
    );

    let team = id(&owner
        .request("POST", "/api/v1/admin/teams", json!({"name":"Eng"}), 201)
        .await["data"]);
    owner
        .request(
            "POST",
            &format!("/api/v1/admin/teams/{team}/members"),
            json!({"userId":alice_id,"role":"member"}),
            200,
        )
        .await;
    let shared = alice.folder(json!({"name":"Specs","teamId":team})).await;
    let nested = alice
        .request(
            "POST",
            FOLDERS,
            json!({"name":"RFCs","parentId":shared}),
            201,
        )
        .await["data"]
        .clone();
    assert_eq!(
        nested["teamId"],
        json!(team),
        "subfolders inherit the parent's team"
    );
    assert_eq!(nested["ownerId"], json!(alice_id));
    assert_eq!(nested["docCount"], 0);
    assert_eq!(
        alice
            .error(
                "POST",
                FOLDERS,
                json!({"name":"x","parentId":private,"teamId":team}),
                400
            )
            .await,
        "FOLDER_SCOPE_MISMATCH"
    );
    assert_eq!(
        alice
            .error("PATCH", &private_path, json!({"parentId":shared}), 400)
            .await,
        "FOLDER_SCOPE_MISMATCH"
    );
    bob.request("GET", &format!("{FOLDERS}?teamId={team}"), Value::Null, 403)
        .await;
    bob.request("POST", FOLDERS, json!({"name":"x","teamId":team}), 403)
        .await;
    assert_eq!(
        bob.error(
            "PATCH",
            &format!("{FOLDERS}/{shared}"),
            json!({"name":"x"}),
            404
        )
        .await,
        "FOLDER_NOT_FOUND"
    );

    let all = alice.get(FOLDERS).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    assert_eq!(
        ids(&alice.get(&format!("{FOLDERS}?teamId={team}")).await),
        sorted(vec![shared.clone(), id(&nested)])
    );
    assert_eq!(
        ids(&alice.get(&format!("{FOLDERS}?scope=personal")).await),
        vec![private.clone()]
    );
    // Instance admins see team folders without membership.
    assert_eq!(
        owner.get(&format!("{FOLDERS}?teamId={team}")).await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // A team-scoped token sees only that team and cannot reach personal folders.
    let scoped = alice
        .token(json!({"name":"team","scopeType":"team","scopeTeamId":team,"roleCeiling":"edit"}))
        .await;
    assert_eq!(
        ids(&scoped.get(FOLDERS).await),
        sorted(vec![shared.clone(), id(&nested)])
    );
    scoped
        .request("PATCH", &private_path, json!({"name":"x"}), 404)
        .await;
    let viewer = alice
        .token(json!({"name":"viewer","roleCeiling":"view"}))
        .await;
    assert_eq!(
        viewer
            .error("POST", FOLDERS, json!({"name":"x"}), 403)
            .await,
        "TOKEN_SCOPE_DENIED"
    );
    let folders = viewer.tool("list_folders", json!({"teamId":team})).await;
    assert_eq!(folders["items"].as_array().unwrap().len(), 2, "{folders}");
    alice
        .request("DELETE", &private_path, Value::Null, 200)
        .await;
    team
}

/// Filing documents, list filters, and deleting folders without deleting documents.
async fn filing(alice: &Client, bob: &Client, team: &str) {
    let top = alice.folder(json!({"name":"Top"})).await;
    let sub = alice.folder(json!({"name":"Sub","parentId":top})).await;
    let team_folder = alice.folder(json!({"name":"Team","teamId":team})).await;
    let filed = alice.doc(json!({"title":"Filed","folderId":sub})).await;
    assert_eq!(filed["folderId"], json!(sub));
    let loose = alice.doc(json!({"title":"Loose"})).await;
    assert!(loose["folderId"].is_null());
    let team_doc = alice
        .doc(json!({"title":"Team doc","teamId":team,"folderId":team_folder}))
        .await;
    assert_eq!(team_doc["folderId"], json!(team_folder));
    assert_eq!(
        alice
            .error("POST", DOCS, json!({"teamId":team,"folderId":sub}), 400)
            .await,
        "FOLDER_SCOPE_MISMATCH"
    );
    assert_eq!(
        alice
            .error("POST", DOCS, json!({"folderId":team_folder}), 400)
            .await,
        "FOLDER_SCOPE_MISMATCH"
    );
    assert_eq!(
        bob.error("POST", DOCS, json!({"folderId":sub}), 404).await,
        "FOLDER_NOT_FOUND"
    );

    let listed = |query: String| async move { ids(&alice.get(&format!("{DOCS}?{query}")).await) };
    assert_eq!(listed(format!("folderId={sub}")).await, vec![id(&filed)]);
    assert!(listed(format!("folderId={top}")).await.is_empty());
    assert_eq!(
        listed(format!("folderId={top}&includeSubfolders=true")).await,
        vec![id(&filed)]
    );
    let unfiled = listed("unfiled=true".into()).await;
    assert!(unfiled.contains(&id(&loose)) && !unfiled.contains(&id(&filed)));
    alice
        .request(
            "GET",
            &format!("{DOCS}?folderId={top}&unfiled=true"),
            Value::Null,
            400,
        )
        .await;
    assert_eq!(
        alice.get(&format!("{FOLDERS}?scope=personal")).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == json!(sub))
            .unwrap()["docCount"],
        1
    );

    let filed_path = format!("{DOCS}/{}", id(&filed));
    let renamed = alice
        .request("PATCH", &filed_path, json!({"title":"Renamed"}), 200)
        .await["data"]
        .clone();
    assert_eq!(
        renamed["folderId"],
        json!(sub),
        "omitted folderId keeps the folder"
    );
    let unfiled_doc = alice
        .request("PATCH", &filed_path, json!({"folderId":null}), 200)
        .await["data"]
        .clone();
    assert!(unfiled_doc["folderId"].is_null());
    alice
        .request("PATCH", &filed_path, json!({"folderId":sub}), 200)
        .await;
    assert_eq!(
        alice
            .error("PATCH", &filed_path, json!({"folderId":team_folder}), 400)
            .await,
        "FOLDER_SCOPE_MISMATCH"
    );

    // Deleting the parent removes the subfolder and moves its document to the root.
    alice
        .request("DELETE", &format!("{FOLDERS}/{top}"), Value::Null, 200)
        .await;
    let survived = alice.get(&filed_path).await;
    assert!(survived["folderId"].is_null());
    assert!(survived["trashedAt"].is_null());
    alice
        .request(
            "PATCH",
            &format!("{FOLDERS}/{sub}"),
            json!({"name":"x"}),
            404,
        )
        .await;
}

/// Backlinks honour `[[slug]]` and `/d/slug`, ignore code, and hide sources the caller cannot view.
async fn backlinks(alice: &Client, bob: &Client, bob_id: Uuid) {
    let target = alice
        .doc(json!({"title":"Target","slug":"target-doc","markdown":"Self [[target-doc]]"}))
        .await;
    let target_id = id(&target);
    let wiki = alice
        .doc(json!({"title":"Wiki","markdown":"See [[target-doc|the target]] twice [[target-doc]]."}))
        .await;
    let path = alice
        .doc(json!({"title":"Path","markdown":"Read [it](/d/target-doc?tab=1#intro)."}))
        .await;
    alice
        .doc(json!({"title":"Code","markdown":"`[[target-doc]]`\n\n```\n[it](/d/target-doc)\n```\n"}))
        .await;
    for (doc, role) in [(&target_id, "view"), (&id(&path), "view")] {
        alice
            .request(
                "POST",
                &format!("{DOCS}/{doc}/members"),
                json!({"userId":bob_id,"role":role}),
                201,
            )
            .await;
    }
    let private = bob
        .doc(json!({"title":"Bob notes","markdown":"Private [[target-doc]]"}))
        .await;

    let route = format!("{DOCS}/{target_id}/backlinks");
    assert_eq!(
        ids(&alice.get(&route).await),
        sorted(vec![id(&wiki), id(&path)])
    );
    assert_eq!(
        ids(&bob.get(&route).await),
        sorted(vec![id(&path), id(&private)])
    );
    let item = alice.get(&route).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == wiki["id"])
        .unwrap()
        .clone();
    assert_eq!(item["slug"], wiki["slug"]);
    assert_eq!(item["title"], "Wiki");
    assert!(item["teamId"].is_null() && item["folderId"].is_null());
    assert!(item["updatedAt"].is_string());

    let outsider = Client {
        app: alice.app.clone(),
        header: ("Cookie", "paraph_cap_fake=cap_unused".into()),
    };
    outsider.request("GET", &route, Value::Null, 401).await;
    let unshared = alice.doc(json!({"title":"Unshared"})).await;
    bob.request(
        "GET",
        &format!("{DOCS}/{}/backlinks", id(&unshared)),
        Value::Null,
        403,
    )
    .await;

    // A token scoped to the target cannot see other documents that link to it.
    let doc_token = alice
        .token(json!({"name":"doc","scopeType":"doc","scopeDocId":target_id,"roleCeiling":"view"}))
        .await;
    assert_eq!(doc_token.get(&route).await["items"], json!([]));
    let agent = alice
        .token(json!({"name":"agent","roleCeiling":"edit"}))
        .await;
    let document = agent.tool("doc_read", json!({"docId":target_id})).await;
    assert_eq!(document["markdown"], "Self [[target-doc]]");
    let via_mcp = agent
        .tool("get_backlinks", json!({"docId":target_id}))
        .await;
    assert_eq!(ids(&via_mcp), sorted(vec![id(&wiki), id(&path)]));
    let folder = agent.tool("doc_create", json!({"title":"Agent"})).await;
    assert!(folder["folderId"].is_null());
    let agent_folder = alice.folder(json!({"name":"Agent folder"})).await;
    let created = agent
        .tool(
            "doc_create",
            json!({"title":"Filed by agent","folderId":agent_folder}),
        )
        .await;
    assert_eq!(created["folderId"], json!(agent_folder));
    let in_folder = agent
        .tool("docs_list", json!({"folderId":agent_folder}))
        .await;
    assert_eq!(ids(&in_folder), vec![id(&created)]);

    // Trashing a source hides it; editing a source re-indexes its links.
    alice
        .request("DELETE", &format!("{DOCS}/{}", id(&path)), Value::Null, 200)
        .await;
    alice
        .request(
            "POST",
            &format!("{DOCS}/{}/import-markdown", id(&wiki)),
            json!({"markdown":"No links any more"}),
            200,
        )
        .await;
    let relinked = alice
        .doc(json!({"title":"Late","markdown":"[[target-doc]]"}))
        .await;
    let mut remaining = Vec::new();
    for _ in 0..50 {
        remaining = ids(&alice.get(&route).await);
        if remaining == vec![id(&relinked)] {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(remaining, vec![id(&relinked)]);
}

/// Hidden sources never crowd out visible ones, and a trashed target has no backlinks page.
async fn paging(alice: &Client, bob: &Client, bob_id: Uuid) {
    let target = alice
        .doc(json!({"title":"Paged","slug":"paged-target"}))
        .await;
    let route = format!("{DOCS}/{}/backlinks", id(&target));
    let visible = alice
        .doc(json!({"title":"Older visible","markdown":"[[paged-target]]"}))
        .await;
    alice
        .request(
            "POST",
            &format!("{DOCS}/{}/members", id(&target)),
            json!({"userId":bob_id,"role":"view"}),
            201,
        )
        .await;
    for n in 0..201 {
        bob.doc(json!({"title":format!("Private {n}"),"markdown":"[[paged-target]]"}))
            .await;
    }
    // An unclosed fence inside a blockquote ends with the quote, so the link after it counts.
    let quoted = alice
        .doc(json!({"title":"Quoted fence","markdown":"> ```\n> [[paged-target]]\n\nAfter [[paged-target]]"}))
        .await;
    assert_eq!(
        ids(&alice.get(&route).await),
        sorted(vec![id(&visible), id(&quoted)])
    );
    assert_eq!(
        bob.get(&route).await["items"].as_array().unwrap().len(),
        200,
        "a page holds at most 200 visible backlinks"
    );

    alice
        .request(
            "DELETE",
            &format!("{DOCS}/{}", id(&target)),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(
        alice.error("GET", &route, Value::Null, 404).await,
        "DOC_NOT_FOUND"
    );
}
