use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::{EphemeralPostgres, EphemeralSqlite, TempDir};
use argon2::password_hash::Encoding;
use axum::{
    body::{to_bytes, Body},
    handler::Handler,
    http::Request,
    routing::any_service,
    Router,
};
use loro::cursor::Side;
use loro::ExportMode;
use loro::{Container, LoroDoc, LoroText, ValueOrContainer};
use paraph_core::{
    apply_raw_markdown_edit, configure_loro_styles, extract_open_suggestions, project_markdown,
    Role, VerifiedActor, WriteMode,
};
use paraph_server::cli::git_sync::{
    apply_markdown, run, run_observed, Direction, GitSyncArgs, SyncReport,
};
use paraph_server::rooms::RoomHub;
use paraph_server::store::{CompactionInput, CreateDocInput, PendingWalUpdate};
use paraph_server::{build_app, Config, DbStore};
use serde_json::{json, Value};
use sqlx::Connection;
use uuid::Uuid;

#[tokio::test]
async fn sqlite_git_sync() {
    let db = EphemeralSqlite::create();
    exercise(db.url()).await;
}

#[tokio::test]
async fn postgres_git_sync() {
    let db = EphemeralPostgres::start();
    exercise(db.url()).await;
}

#[tokio::test]
async fn sqlite_git_sync_safety() {
    let db = EphemeralSqlite::create();
    safety(db.url()).await;
}

#[tokio::test]
async fn postgres_git_sync_safety() {
    let db = EphemeralPostgres::start();
    safety(db.url()).await;
}

#[tokio::test]
async fn sqlite_git_sync_keeps_files_edited_between_phases() {
    let db = EphemeralSqlite::create();
    phase_race(db.url()).await;
}

#[tokio::test]
async fn sqlite_git_sync_dry_run_matches_handoff() {
    let db = EphemeralSqlite::create();
    handoff(db.url()).await;
}

/// A dev-mode app for setup and checks. Closing it flushes room state to the database.
struct Api {
    app: Router,
    hub: RoomHub,
}

impl Api {
    fn new(store: &DbStore) -> Self {
        let mut config = Config::default();
        config.app.public_url = "http://localhost".into();
        config.auth.dev_open_access = true;
        let (app, hub) = build_app(config, store.clone());
        Self { app, hub }
    }

    async fn call(&self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let request = Request::builder()
            .method(method)
            .uri(path)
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
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)))
    }

    async fn close(self) {
        self.hub.shutdown_all().await.unwrap();
    }
}

struct Repo {
    dir: TempDir,
    work: PathBuf,
    remote: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new("paraph-gitsync");
        let work = dir.path.join("work");
        let remote = dir.path.join("remote.git");
        let hooks = dir.path.join("no-hooks");
        fs::create_dir_all(&hooks).unwrap();
        git(
            &dir.path,
            &["init", "--quiet", "--bare", "-b", "main", "remote.git"],
        );
        git(&dir.path, &["init", "--quiet", "-b", "main", "work"]);
        for (key, value) in [
            ("commit.gpgsign", "false"),
            ("core.hooksPath", hooks.to_str().unwrap()),
            ("user.name", "Tester"),
            ("user.email", "tester@example.org"),
        ] {
            git(&work, &["config", key, value]);
        }
        git(
            &work,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        Self { dir, work, remote }
    }

    fn file(&self, rel: &str) -> String {
        fs::read_to_string(self.work.join(rel)).unwrap()
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.work.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn head(&self) -> String {
        git(&self.work, &["rev-parse", "HEAD"])
    }

    fn status(&self) -> String {
        git(
            &self.work,
            &["status", "--porcelain", "--untracked-files=all"],
        )
    }

    fn args(&self, direction: Direction) -> GitSyncArgs {
        GitSyncArgs {
            repo: self.work.clone(),
            config: None,
            direction,
            team: None,
            branch: None,
            remote: "origin".into(),
            push: false,
            author_name: "Paraph Sync".into(),
            author_email: "paraph-sync@localhost".into(),
            dry_run: false,
        }
    }
}

/// Test-side git calls ignore the developer's global configuration.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

async fn sync(store: &DbStore, args: &GitSyncArgs) -> SyncReport {
    run(store, &Config::default(), args).await.unwrap()
}

async fn persisted(store: &DbStore, id: Uuid) -> LoroDoc {
    let state = store.load_room_state(id).await.unwrap();
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    doc.import(&state.snapshot_blob).unwrap();
    for update in state.tail_updates {
        doc.import(&update.update_blob).unwrap();
    }
    doc
}

fn baseline(doc: &LoroDoc) -> String {
    project_markdown(doc, paraph_core::MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown
}

fn block_text(doc: &LoroDoc, index: usize) -> LoroText {
    let Some(ValueOrContainer::Container(Container::List(blocks))) =
        doc.get_map("doc").get("children")
    else {
        panic!("missing blocks");
    };
    let Some(ValueOrContainer::Container(Container::Map(block))) = blocks.get(index) else {
        panic!("missing block {index}");
    };
    let Some(ValueOrContainer::Container(Container::List(children))) = block.get("children") else {
        panic!("missing block children");
    };
    let Some(ValueOrContainer::Container(Container::Text(text))) = children.get(0) else {
        panic!("missing block text");
    };
    text
}

fn base64(bytes: &[u8]) -> String {
    let mut buffer = vec![0; Encoding::B64.encoded_len(bytes)];
    Encoding::B64.encode(bytes, &mut buffer).unwrap().to_owned()
}

fn id(value: &Value) -> Uuid {
    value["data"]["id"].as_str().unwrap().parse().unwrap()
}

const ALPHA: &str = "# Alpha\n\nThe anchor stays.\n\nSecond paragraph.\n";

async fn exercise(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let repo = Repo::new();

    let plain = TempDir::new("paraph-gitsync-plain");
    let mut args = repo.args(Direction::Both);
    args.repo = plain.path.clone();
    let err = run(&store, &Config::default(), &args)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("not a Git work tree"), "{err}");

    // Paraph state: nested folders, an anchored comment and a pending suggestion.
    let api = Api::new(&store);
    let eng = id(&api
        .call("POST", "/api/v1/folders", json!({"name":"Eng"}), 201)
        .await);
    let rfcs = id(&api
        .call(
            "POST",
            "/api/v1/folders",
            json!({"name":"RFCs","parentId":eng}),
            201,
        )
        .await);
    let alpha = id(&api
        .call(
            "POST",
            "/api/v1/docs",
            json!({"title":"Alpha","slug":"alpha-doc","tags":["rfc"],"folderId":rfcs,"markdown":ALPHA}),
            201,
        )
        .await);
    let beta = id(&api
        .call(
            "POST",
            "/api/v1/docs",
            json!({"title":"Beta","slug":"beta-doc","markdown":"Beta text links [[alpha-doc]].\n"}),
            201,
        )
        .await);
    let text = block_text(&persisted(&store, alpha).await, 1);
    let start = text.get_cursor(4, Side::Right).unwrap();
    let end = text.get_cursor(9, Side::Left).unwrap();
    api.call(
        "POST",
        &format!("/api/v1/docs/{alpha}/comments"),
        json!({"bodyMd":"Keep this","quotedText":"anchor","startCursor":base64(&start.encode()),"endCursor":base64(&end.encode())}),
        201,
    )
    .await;
    api.call(
        "POST",
        &format!("/api/v1/docs/{alpha}/import-markdown"),
        json!({"markdown":"# Alpha\n\nThe anchor stays.\n\nSecond paragraph, suggested.\n","mode":"suggest"}),
        200,
    )
    .await;
    api.close().await;

    // Push: nested folders become directories with deterministic frontmatter.
    let mut push = repo.args(Direction::Push);
    push.push = true;
    let report = sync(&store, &push).await;
    assert_eq!(report.written, ["Eng/RFCs/alpha-doc.md", "beta-doc.md"]);
    assert!(report.pushed);
    assert!(repo
        .file("beta-doc.md")
        .contains("Beta text links [[alpha-doc]]."));
    assert_eq!(
        repo.file("Eng/RFCs/alpha-doc.md"),
        format!("---\nparaph_id: {alpha}\nslug: alpha-doc\ntitle: \"Alpha\"\ntags: [\"rfc\"]\nfolder: \"Eng/RFCs\"\n---\n\n{ALPHA}")
    );
    let manifest: Value = serde_json::from_str(&repo.file(".paraph-sync.json")).unwrap();
    assert_eq!(manifest["schemaVersion"], 1);
    assert_eq!(manifest["docs"][0]["docId"], json!(alpha));
    assert_eq!(manifest["docs"][0]["path"], "Eng/RFCs/alpha-doc.md");
    assert_eq!(manifest["docs"][1]["slug"], "beta-doc");
    assert!(
        manifest["docs"][1]["lastSyncedHash"]
            .as_str()
            .unwrap()
            .len()
            == 64
    );
    assert_eq!(repo.status(), "");
    let head = repo.head();
    assert_eq!(report.commit.as_deref(), Some(head.trim()));
    assert_eq!(
        git(&repo.work, &["log", "-1", "--format=%an <%ae>|%cn"]).trim(),
        "Paraph Sync <paraph-sync@localhost>|Paraph Sync"
    );
    assert_eq!(git(&repo.remote, &["rev-parse", "main"]), head);

    // A second run with nothing changed is a no-op.
    let mut both = repo.args(Direction::Both);
    both.branch = Some("main".into());
    let report = sync(&store, &both).await;
    assert!(report.written.is_empty() && report.created.is_empty() && report.updated.is_empty());
    assert!(report.commit.is_none());
    assert_eq!(repo.head(), head);
    let both = repo.args(Direction::Both);

    // Pull a new file: create the folder chain, the document, and its links.
    let content = "# New note\n\nSee [[beta-doc]].\n\n[![CI](badge.svg)](build)\n\nA claim.[^1]\n\n[^1]: note\n\n2. [x] deploy";
    repo.write(
        "Eng/Notes/new-note.md",
        &format!("{content}\n\n<b>text</b>\n"),
    );
    let report = sync(&store, &both).await;
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("new-note.md") && w.contains("HTML")));
    assert!(repo.file("Eng/Notes/new-note.md").contains(content));
    assert_eq!(report.created, ["Eng/Notes/new-note.md"]);
    assert_eq!(report.created_folders, ["Eng/Notes"]);
    assert_eq!(report.written, ["Eng/Notes/new-note.md"]);
    let note = store.get_doc_by_slug("new-note").await.unwrap().unwrap();
    assert_eq!(note.title, "new-note");
    assert!(repo
        .file("Eng/Notes/new-note.md")
        .starts_with(&format!("---\nparaph_id: {}\n", note.id)));
    assert_eq!(repo.status(), "");
    let api = Api::new(&store);
    let folders = api
        .call("GET", "/api/v1/folders?scope=personal", Value::Null, 200)
        .await;
    let notes = folders["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "Notes")
        .unwrap()
        .clone();
    assert_eq!(notes["parentId"], json!(eng));
    assert_eq!(note.folder_id.map(|f| json!(f)), Some(notes["id"].clone()));
    let backlinks = api
        .call(
            "GET",
            &format!("/api/v1/docs/{beta}/backlinks"),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(backlinks["data"]["items"][0]["id"], json!(note.id));
    api.close().await;

    // Pull an edit: patch the replica in place, keeping the comment and the suggestion.
    let edited = repo
        .file("Eng/RFCs/alpha-doc.md")
        .replace("title: \"Alpha\"", "title: \"Alpha (git)\"")
        + "\nAdded from Git.\n";
    repo.write("Eng/RFCs/alpha-doc.md", &edited);
    let report = sync(&store, &both).await;
    assert_eq!(report.updated, ["Eng/RFCs/alpha-doc.md"]);
    assert!(report.conflicts.is_empty());
    let doc = persisted(&store, alpha).await;
    assert_eq!(baseline(&doc), format!("{ALPHA}\nAdded from Git."));
    assert_eq!(extract_open_suggestions(&doc).unwrap().len(), 1);
    assert_eq!(
        store.get_doc_by_id(alpha).await.unwrap().unwrap().title,
        "Alpha (git)"
    );
    let api = Api::new(&store);
    let comments = api
        .call(
            "GET",
            &format!("/api/v1/docs/{alpha}/comments"),
            Value::Null,
            200,
        )
        .await;
    let comment = &comments["data"]["comments"][0];
    assert_eq!(comment["anchorOrphaned"], false, "{comments}");
    assert_eq!(comment["status"], "open");
    let critic = api
        .call(
            "GET",
            &format!("/api/v1/docs/{alpha}/export?format=critic"),
            Value::Null,
            200,
        )
        .await;
    assert!(
        critic.as_str().unwrap().contains("{==anchor==}{>>"),
        "{critic}"
    );
    api.close().await;
    assert_eq!(repo.status(), "");
    let head = repo.head();
    assert!(sync(&store, &both).await.commit.is_none());
    assert_eq!(repo.head(), head);

    // Conflict: both sides changed, so the Git revision becomes an attributed suggestion.
    let api = Api::new(&store);
    let paraph_text = "Beta text links [[alpha-doc]].\n\nParaph addition.\n";
    api.call(
        "POST",
        &format!("/api/v1/docs/{beta}/import-markdown"),
        json!({"markdown":paraph_text}),
        200,
    )
    .await;
    api.close().await;
    let git_side = repo
        .file("beta-doc.md")
        .replace("Beta text links", "Beta text from Git links");
    repo.write("beta-doc.md", &git_side);
    let report = sync(&store, &both).await;
    assert!(report.updated.is_empty());
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].path, "beta-doc.md");
    let doc = persisted(&store, beta).await;
    assert!(baseline(&doc).contains("Paraph addition."));
    let suggestions = extract_open_suggestions(&doc).unwrap();
    assert_eq!(suggestions.len(), 1, "{suggestions:?}");
    assert_eq!(suggestions[0].author_id, "git-sync");
    assert_eq!(suggestions[0].author_name, "Paraph Sync");
    assert_eq!(
        report.conflicts[0].suggestion_id.as_deref(),
        Some(suggestions[0].id.as_str())
    );
    assert!(repo.file("beta-doc.md").contains("Paraph addition."));
    assert!(git(&repo.work, &["log", "-1", "--format=%B"]).contains("beta-doc.md"));
    let report = sync(&store, &both).await;
    assert!(report.conflicts.is_empty() && report.commit.is_none());
    assert_eq!(
        extract_open_suggestions(&persisted(&store, beta).await)
            .unwrap()
            .len(),
        1
    );

    // Trash: remove only the tracked file and its emptied folder; untracked files stay put.
    let outside = repo.dir.path.join("outside.md");
    fs::write(&outside, "outside").unwrap();
    std::os::unix::fs::symlink(&outside, repo.work.join("linked.md")).unwrap();
    repo.write("README.md", "# My repo\n");
    store.trash_doc(note.id).await.unwrap();
    let report = sync(&store, &both).await;
    assert_eq!(report.deleted, ["Eng/Notes/new-note.md"]);
    assert!(report.created.is_empty());
    assert!(!repo.work.join("Eng/Notes").exists());
    assert_eq!(repo.file("README.md"), "# My repo\n");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside");
    assert_eq!(repo.status(), "?? README.md\n?? linked.md\n");
    assert!(!repo.file(".paraph-sync.json").contains("new-note"));

    // Dry run reports the plan without touching the repository or the database.
    store
        .update_doc_meta(beta, Some("Beta renamed".into()), None)
        .await
        .unwrap();
    repo.write("draft.md", "# Draft\n");
    let (head, status, beta_file, manifest) = (
        repo.head(),
        repo.status(),
        repo.file("beta-doc.md"),
        repo.file(".paraph-sync.json"),
    );
    let mut dry = repo.args(Direction::Both);
    dry.dry_run = true;
    dry.push = true;
    let report = sync(&store, &dry).await;
    assert!(report.dry_run);
    assert_eq!(report.created, ["draft.md"]);
    assert_eq!(report.written, ["beta-doc.md"]);
    assert!(report.commit.is_none() && !report.pushed);
    assert_eq!(repo.head(), head);
    assert_eq!(repo.status(), status);
    assert_eq!(repo.file("beta-doc.md"), beta_file);
    assert_eq!(repo.file(".paraph-sync.json"), manifest);
    assert!(store.get_doc_by_slug("draft").await.unwrap().is_none());

    // Manifest paths that escape the work tree are refused.
    let escaped = manifest.replace("\"beta-doc.md\"", "\"../escape.md\"");
    repo.write(".paraph-sync.json", &escaped);
    let err = run(&store, &Config::default(), &both)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("unsafe repository path"), "{err}");
}

async fn fails(store: &DbStore, args: &GitSyncArgs) -> String {
    run(store, &Config::default(), args)
        .await
        .unwrap_err()
        .to_string()
}

async fn doc(api: &Api, slug: &str, markdown: &str) -> Uuid {
    id(&api
        .call(
            "POST",
            "/api/v1/docs",
            json!({"title":slug,"slug":slug,"markdown":markdown}),
            201,
        )
        .await)
}

/// Regression coverage for concurrent writers, unsafe or unreadable files, retries, and dry runs.
async fn safety(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let repo = Repo::new();
    let both = repo.args(Direction::Both);
    let push_only = repo.args(Direction::Push);
    let api = Api::new(&store);
    let one = doc(&api, "one", "One body.\n").await;
    let two = doc(&api, "two", "Two body.\n").await;
    let three = doc(&api, "three", "Three body.\n").await;
    let four = doc(&api, "four", "Four body.\n").await;
    let readme = doc(&api, "readme", "Not the repository README.\n").await;
    api.close().await;
    sync(&store, &both).await;
    assert_eq!(repo.status(), "");
    // A document slugged "readme" gets a distinct file name; even when both its short and full
    // fallback names are already claimed by other active documents, every doc gets a unique path.
    let readme_stem = format!("readme-{}", &readme.simple().to_string()[24..]);
    let readme_file = format!("{readme_stem}.md");
    assert!(repo
        .file(&readme_file)
        .contains("Not the repository README."));
    assert!(!repo.work.join("readme.md").exists());
    let readme_full_stem = format!("readme-{}", readme.simple());
    let api = Api::new(&store);
    let hold_folder = id(&api
        .call("POST", "/api/v1/folders", json!({"name":"Hold"}), 201)
        .await);
    api.call(
        "PATCH",
        &format!("/api/v1/docs/{readme}"),
        json!({"folderId": hold_folder}),
        200,
    )
    .await;
    let twin_short = doc(&api, &readme_stem, "Short readme twin.\n").await;
    let twin_full = doc(&api, &readme_full_stem, "Full readme twin.\n").await;
    sync(&store, &both).await;
    api.call(
        "PATCH",
        &format!("/api/v1/docs/{readme}"),
        json!({"folderId": null}),
        200,
    )
    .await;
    api.call(
        "DELETE",
        &format!("/api/v1/folders/{hold_folder}"),
        json!({}),
        200,
    )
    .await;
    api.close().await;
    sync(&store, &both).await;
    let readme_full_file = format!("{readme_full_stem}.md");
    let disambiguated = format!("{readme_full_stem}-2.md");
    assert!(repo.file(&readme_file).contains("Short readme twin."));
    assert!(repo.file(&readme_full_file).contains("Full readme twin."));
    assert!(repo
        .file(&disambiguated)
        .contains("Not the repository README."));
    assert!(sync(&store, &both).await.commit.is_none());
    store.trash_doc(twin_short).await.unwrap();
    store.trash_doc(twin_full).await.unwrap();
    sync(&store, &both).await;
    assert!(!repo.work.join(&readme_full_file).exists());
    assert!(sync(&store, &both).await.commit.is_none());

    // A running server holds the database lock shared; writing syncs need it exclusively.
    let mut config = Config::default();
    config.app.public_url = "http://localhost".into();
    let (app, hub) = build_app(config, store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(paraph_server::api::serve_until_shutdown(
        listener,
        app,
        hub,
        async {
            let _ = stopped.await;
        },
    ));
    // The server answers only after it holds its lock.
    assert_eq!(
        crate::support::http_req(addr, "GET", "/healthz", None, None)
            .await
            .status,
        200
    );
    let err = fails(&store, &both).await;
    assert!(err.contains("Stop paraph serve"), "{err}");
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert!(sync(&store, &both).await.commit.is_none());
    let serve = store.serve_lock().await.unwrap();
    let second_server = store.serve_lock().await.unwrap();
    let err = fails(&store, &both).await;
    assert!(err.contains("Stop paraph serve"), "{err}");
    let mut dry = repo.args(Direction::Both);
    dry.dry_run = true;
    sync(&store, &dry).await;
    // Opening the database through a symlink still meets the same lock, and filenames containing
    // `mode=memory` still take a file-backed lock.
    if let Some(path) = url.strip_prefix("sqlite://") {
        let alias = Path::new(path).with_file_name("alias.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let aliased = DbStore::connect(&format!("sqlite://{}", alias.display()))
            .await
            .unwrap();
        let err = fails(&aliased, &both).await;
        assert!(err.contains("Stop paraph serve"), "{err}");
        aliased.close().await;
        fs::remove_file(&alias).unwrap();

        let tricky = Path::new(path).with_file_name("foo-mode=memory.db");
        let tricky_url = format!("sqlite://{}?mode=rwc", tricky.display());
        let tricky_store = DbStore::connect(&tricky_url).await.unwrap();
        let tricky_serve = tricky_store.serve_lock().await.unwrap();
        let tricky_err = fails(&tricky_store, &both).await;
        assert!(tricky_err.contains("Stop paraph serve"), "{tricky_err}");
        tricky_serve.release().await;
        tricky_store.close().await;
        for suffix in ["", "-wal", "-shm", ".paraph.lock"] {
            let mut p = tricky.as_os_str().to_owned();
            p.push(suffix);
            let _ = fs::remove_file(Path::new(&p));
        }
    }
    serve.release().await;
    second_server.release().await;
    let git_dir = git(&repo.work, &["rev-parse", "--absolute-git-dir"]);
    let repo_lock = fs::File::create(Path::new(git_dir.trim()).join(".paraph-sync.lock")).unwrap();
    repo_lock.try_lock().unwrap();
    let err = fails(&store, &both).await;
    assert!(err.contains("another paraph git-sync is running"), "{err}");
    drop(repo_lock);
    assert!(sync(&store, &both).await.commit.is_none());

    // Snapshot replacement refuses to overwrite WAL updates written after it read the document.
    let marker = store.snapshot_marker(four).await.unwrap();
    let state = store.load_room_state(four).await.unwrap();
    live_edit(&store, four, "Four, edited live.\n").await;
    let stale = CompactionInput {
        doc_id: four,
        snapshot_epoch: state.snapshot_epoch,
        last_seq: state.last_seq,
        version_vector: state.snapshot_blob.clone(),
        frontiers: Vec::new(),
        shallow_since_frontiers: None,
        snapshot_blob: state.snapshot_blob.clone(),
        content_md: Some("stale".into()),
        open_suggestions_count: None,
    };
    let err = store.replace_snapshot(stale, &marker).await.unwrap_err();
    assert!(err.to_string().contains("changed while git-sync"), "{err}");
    assert_eq!(
        baseline(&persisted(&store, four).await),
        "Four, edited live."
    );

    // A pull decides against the snapshot it read; a room edit landing before its write wins.
    let observed = store.snapshot_marker(four).await.unwrap();
    live_edit(&store, four, "Four, edited again.\n").await;
    let err = apply_markdown(
        &store,
        four,
        &observed,
        "Four from Git.\n",
        WriteMode::DirectEdit,
        &actor(),
        usize::MAX,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("changed while git-sync"), "{err}");
    assert_eq!(
        baseline(&persisted(&store, four).await),
        "Four, edited again."
    );
    let fresh = store.snapshot_marker(four).await.unwrap();
    apply_markdown(
        &store,
        four,
        &fresh,
        "Four from Git.\n",
        WriteMode::DirectEdit,
        &actor(),
        usize::MAX,
    )
    .await
    .unwrap();
    assert_eq!(baseline(&persisted(&store, four).await), "Four from Git.");

    // Unreadable or non-UTF-8 files fail the sync instead of being overwritten.
    store
        .update_doc_meta(one, Some("One renamed".into()), None)
        .await
        .unwrap();
    let original = fs::read(repo.work.join("one.md")).unwrap();
    fs::write(repo.work.join("one.md"), [0xff, 0xfe, 0x00]).unwrap();
    for args in [&push_only, &both] {
        let err = fails(&store, args).await;
        assert!(err.contains("one.md is not valid UTF-8"), "{err}");
        assert_eq!(
            fs::read(repo.work.join("one.md")).unwrap(),
            [0xff, 0xfe, 0x00]
        );
    }
    fs::write(repo.work.join("one.md"), &original).unwrap();

    // A failed commit is retried by the next run even though nothing new gets written.
    let hook = repo.dir.path.join("no-hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(
        &hook,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    let head = repo.head();
    let err = fails(&store, &both).await;
    assert!(err.contains("git commit failed"), "{err}");
    assert_eq!(repo.head(), head);
    assert!(repo.file("one.md").contains("One renamed"));
    fs::remove_file(&hook).unwrap();
    let report = sync(&store, &both).await;
    assert!(report.written.is_empty());
    assert!(report.commit.is_some());
    assert_eq!(repo.status(), "");

    // A failed push is retried by the next run.
    let remote = repo.remote.to_str().unwrap().to_owned();
    git(
        &repo.work,
        &[
            "remote",
            "set-url",
            "origin",
            "/nonexistent/paraph-remote.git",
        ],
    );
    let mut pushing = repo.args(Direction::Both);
    pushing.push = true;
    store
        .update_doc_meta(two, Some("Two renamed".into()), None)
        .await
        .unwrap();
    assert!(fails(&store, &pushing).await.contains("git push"));
    let committed = repo.head();
    git(&repo.work, &["remote", "set-url", "origin", &remote]);
    let report = sync(&store, &pushing).await;
    assert!(report.commit.is_none() && report.pushed);
    assert_eq!(git(&repo.remote, &["rev-parse", "main"]), committed);

    // A file moved with unchanged bytes moves the document instead of being recreated.
    fs::create_dir_all(repo.work.join("Reports")).unwrap();
    fs::rename(repo.work.join("two.md"), repo.work.join("Reports/two.md")).unwrap();
    let report = sync(&store, &both).await;
    assert_eq!(report.updated, ["Reports/two.md"]);
    assert_eq!(report.created_folders, ["Reports"]);
    assert!(!repo.work.join("two.md").exists());
    assert!(repo.file("Reports/two.md").contains("folder: \"Reports\""));
    assert!(store
        .get_doc_by_id(two)
        .await
        .unwrap()
        .unwrap()
        .folder_id
        .is_some());
    assert!(repo
        .file(".paraph-sync.json")
        .contains("\"Reports/two.md\""));
    assert_eq!(repo.status(), "");

    // An interrupted conflict run does not propose the same Git revision twice.
    let api = Api::new(&store);
    api.call(
        "POST",
        &format!("/api/v1/docs/{three}/import-markdown"),
        json!({"markdown":"Three body.\n\nParaph side.\n"}),
        200,
    )
    .await;
    api.close().await;
    let manifest = repo.file(".paraph-sync.json");
    let git_side = repo
        .file("three.md")
        .replace("Three body.", "Three from Git.");
    repo.write("three.md", &git_side);
    let first = sync(&store, &both).await;
    repo.write(".paraph-sync.json", &manifest);
    repo.write("three.md", &git_side);
    let retry = sync(&store, &both).await;
    assert_eq!(first.conflicts.len(), 1);
    assert_eq!(retry.conflicts.len(), 1);
    let id = first.conflicts[0].suggestion_id.clone().unwrap();
    assert!(id.starts_with("git-sync-"));
    assert_eq!(
        retry.conflicts[0].suggestion_id.as_deref(),
        Some(id.as_str())
    );
    let open = extract_open_suggestions(&persisted(&store, three).await).unwrap();
    assert_eq!(
        open.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        [id.as_str()]
    );
    assert_eq!(repo.status(), "");

    // Manifest entries must be unique Markdown paths other than READMEs.
    let manifest = repo.file(".paraph-sync.json");
    let parsed: Value = serde_json::from_str(&manifest).unwrap();
    let first_path = parsed["docs"][0]["path"].as_str().unwrap().to_owned();
    let second_path = parsed["docs"][1]["path"].as_str().unwrap().to_owned();
    let first_doc = parsed["docs"][0]["docId"].as_str().unwrap().to_owned();
    let second_doc = parsed["docs"][1]["docId"].as_str().unwrap().to_owned();
    for (bad, message) in [
        (
            manifest.replace(&format!("\"{first_path}\""), "\"notes.txt\""),
            "must name a Markdown document",
        ),
        (
            manifest.replace(&format!("\"{first_path}\""), "\"README.md\""),
            "must name a Markdown document",
        ),
        (
            manifest.replace(&format!("\"{second_path}\""), &format!("\"{first_path}\"")),
            "is listed twice",
        ),
        (manifest.replace(&second_doc, &first_doc), "repeats a docId"),
    ] {
        repo.write(".paraph-sync.json", &bad);
        let err = fails(&store, &both).await;
        assert!(err.contains(message), "{message}: {err}");
    }
    repo.write(".paraph-sync.json", &manifest);

    // A tracked file swapped for a symlink is never followed or deleted.
    let outside = repo.dir.path.join("outside.md");
    fs::write(&outside, "outside").unwrap();
    fs::remove_file(repo.work.join("four.md")).unwrap();
    std::os::unix::fs::symlink(&outside, repo.work.join("four.md")).unwrap();
    store.trash_doc(four).await.unwrap();
    let err = fails(&store, &both).await;
    assert!(err.contains("unsafe repository path 'four.md'"), "{err}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside");
    fs::remove_file(repo.work.join("four.md")).unwrap();
    git(&repo.work, &["checkout", "--", "four.md"]);

    // A tracked file with local edits survives its document's trashing.
    repo.write("four.md", &(repo.file("four.md") + "\nLocal edit.\n"));
    let report = sync(&store, &push_only).await;
    assert!(report.deleted.is_empty());
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.starts_with("four.md: has edits")),
        "{report:?}"
    );
    assert!(repo.file("four.md").ends_with("Local edit.\n"));
    assert!(repo.file(".paraph-sync.json").contains("\"four.md\""));

    // A non-UTF-8 file for a trashed document fails the run and keeps its bytes.
    let edited = repo.file("four.md");
    fs::write(repo.work.join("four.md"), [0xff, 0xfe]).unwrap();
    let err = fails(&store, &push_only).await;
    assert!(err.contains("four.md is not valid UTF-8"), "{err}");
    assert_eq!(fs::read(repo.work.join("four.md")).unwrap(), [0xff, 0xfe]);
    repo.write("four.md", &edited);

    // An error reading an active file aborts push before any trashed document's file is unlinked.
    let api = Api::new(&store);
    let deferred = doc(&api, "deferred", "Deferred removal.\n").await;
    api.close().await;
    sync(&store, &push_only).await;
    assert!(repo.work.join("deferred.md").exists());
    store.trash_doc(deferred).await.unwrap();
    let one_saved = repo.file("one.md");
    fs::write(repo.work.join("one.md"), [0xff, 0xfe]).unwrap();
    let err = fails(&store, &push_only).await;
    assert!(err.contains("one.md is not valid UTF-8"), "{err}");
    assert!(repo.work.join("deferred.md").exists());
    assert!(!repo.status().contains("deferred.md"));
    repo.write("one.md", &one_saved);
    sync(&store, &push_only).await;
    assert!(!repo.work.join("deferred.md").exists());

    dry_runs(url, &store, &repo).await;
}

/// A dry run opens the database read-only and changes nothing on disk.
async fn dry_runs(url: &str, store: &DbStore, repo: &Repo) {
    let mut dry = repo.args(Direction::Both);
    dry.dry_run = true;
    repo.write("planned.md", "# Planned\n");
    // While the SQLite WAL database is still open, a dry run through a symlink must see live WAL frames.
    if let Some(path) = url.strip_prefix("sqlite://") {
        let one = store
            .list_docs(&Default::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .find(|d| d.slug == "one")
            .unwrap();
        store
            .update_doc_meta(one.id, Some("One live in WAL".into()), None)
            .await
            .unwrap();
        let alias = Path::new(path).with_file_name("dry-alias.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let alias_ro = DbStore::connect_read_only(&format!("sqlite://{}", alias.display()))
            .await
            .unwrap();
        let seen = alias_ro.get_doc_by_id(one.id).await.unwrap().unwrap();
        assert_eq!(seen.title, "One live in WAL");
        let report = sync(&alias_ro, &dry).await;
        assert!(report.written.iter().any(|p| p == "one.md"), "{report:?}");
        alias_ro.close().await;
        fs::remove_file(&alias).unwrap();
    }
    let docs = store.list_docs(&Default::default()).await.unwrap().total;
    store.close().await;
    // Pooled connections that close at the same moment can leave -wal and -shm behind.
    // A single last connection folds the WAL back and removes both.
    if url.starts_with("sqlite:") {
        let mut last = sqlx::SqliteConnection::connect(url).await.unwrap();
        sqlx::query("SELECT count(*) FROM docs")
            .execute(&mut last)
            .await
            .unwrap();
        last.close().await.unwrap();
    }
    let snapshot = |path: &Path| {
        let mut entries: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().into_string().unwrap(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        entries.sort();
        entries
    };
    let database_dir = url
        .strip_prefix("sqlite://")
        .map(|p| Path::new(p).parent().unwrap().to_owned());
    let before = database_dir.as_deref().map(snapshot);
    if let Some(files) = &before {
        assert!(
            files
                .iter()
                .all(|(name, _)| !name.ends_with("-wal") && !name.ends_with("-shm")),
            "{:?}",
            files.iter().map(|f| &f.0).collect::<Vec<_>>()
        );
    }
    let read_only = DbStore::connect_read_only(url).await.unwrap();
    let (head, status) = (repo.head(), repo.status());
    let report = sync(&read_only, &dry).await;
    assert_eq!(report.created, ["planned.md"]);
    assert_eq!((repo.head(), repo.status()), (head, status));
    assert_eq!(
        read_only
            .list_docs(&Default::default())
            .await
            .unwrap()
            .total,
        docs
    );
    assert!(read_only
        .create_doc(CreateDocInput::default())
        .await
        .is_err());
    fs::remove_file(repo.work.join("planned.md")).unwrap();
    read_only.close().await;
    assert_eq!(database_dir.as_deref().map(snapshot), before);

    // A stale alias sidecar beside a symlink to a closed database must not disable immutable mode.
    if let Some(path) = url.strip_prefix("sqlite://") {
        let dir = database_dir.as_ref().unwrap();
        let alias_dir = dir.parent().unwrap().join("stale-alias-dir");
        fs::create_dir_all(&alias_dir).unwrap();
        let stale_alias = alias_dir.join("stale-alias.db");
        std::os::unix::fs::symlink(path, &stale_alias).unwrap();
        fs::write(alias_dir.join("stale-alias.db-wal"), b"").unwrap();
        repo.write("planned.md", "# Planned\n");
        let stale_ro = DbStore::connect_read_only(&format!("sqlite://{}", stale_alias.display()))
            .await
            .unwrap();
        let report = sync(&stale_ro, &dry).await;
        assert_eq!(report.created, ["planned.md"]);
        stale_ro.close().await;
        fs::remove_file(repo.work.join("planned.md")).unwrap();
        fs::remove_dir_all(&alias_dir).unwrap();
        assert_eq!(snapshot(dir), *before.as_ref().unwrap());
    }

    if let Some(dir) = database_dir {
        let missing = dir.join("missing.db");
        let err = DbStore::connect_read_only(&format!("sqlite://{}", missing.display()))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("does not exist"), "{err}");
        assert!(!missing.exists());
    }
}

fn actor() -> VerifiedActor {
    VerifiedActor {
        actor_key: "user:test".into(),
        display_name: "Test".into(),
        role: Role::Edit,
    }
}

/// Appends a WAL update the way a live room would, leaving the snapshot untouched.
async fn live_edit(store: &DbStore, id: Uuid, markdown: &str) {
    let state = store.load_room_state(id).await.unwrap();
    let replica = persisted(store, id).await;
    let before = replica.oplog_vv();
    apply_raw_markdown_edit(&replica, markdown, WriteMode::DirectEdit, &actor()).unwrap();
    replica.commit();
    store
        .append_updates(
            id,
            state.snapshot_epoch,
            &[PendingWalUpdate {
                actor_name: None,
                actor_user_id: None,
                actor_link_id: None,
                actor_key: "user:test".into(),
                update_blob: replica.export(ExportMode::updates(&before)).unwrap(),
            }],
            None,
            None,
        )
        .await
        .unwrap();
}

/// An active document planned onto a trashed document's tracked path must not overwrite that
/// file when someone edits it after planning, nor record the path twice in the manifest.
async fn phase_race(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let repo = Repo::new();
    let push_only = repo.args(Direction::Push);
    let api = Api::new(&store);
    let tee = doc(&api, "tee", "Tee body.\n").await;
    api.close().await;
    sync(&store, &push_only).await;

    // The trashed document's tracked file now sits where the new document's file belongs.
    store.trash_doc(tee).await.unwrap();
    fs::rename(repo.work.join("tee.md"), repo.work.join("alpha.md")).unwrap();
    let manifest = repo
        .file(".paraph-sync.json")
        .replace("\"tee.md\"", "\"alpha.md\"");
    repo.write(".paraph-sync.json", &manifest);
    let api = Api::new(&store);
    let alpha = doc(&api, "alpha", "Alpha body.\n").await;
    api.close().await;

    let edited = repo.file("alpha.md") + "\nEdited during the sync.\n";
    let report = run_observed(
        &store,
        &Config::default(),
        &push_only,
        &mut |work: &Path| fs::write(work.join("alpha.md"), &edited).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(repo.file("alpha.md"), edited);
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.starts_with("alpha.md: has edits")),
        "{report:?}"
    );
    let tracked = |manifest: &str| -> Vec<(String, String)> {
        let parsed: Value = serde_json::from_str(manifest).unwrap();
        parsed["docs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["docId"].as_str().unwrap().to_owned(),
                    e["path"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(
        tracked(&repo.file(".paraph-sync.json")),
        [(tee.to_string(), "alpha.md".to_owned())]
    );

    // The next run gives the new document its own file and keeps the edited one.
    let report = sync(&store, &push_only).await;
    let alpha_file = format!("alpha-{}.md", &alpha.simple().to_string()[24..]);
    assert_eq!(report.written, std::slice::from_ref(&alpha_file));
    assert_eq!(repo.file("alpha.md"), edited);
    let mut entries = tracked(&repo.file(".paraph-sync.json"));
    entries.sort();
    let mut expected = vec![
        (tee.to_string(), "alpha.md".to_owned()),
        (alpha.to_string(), alpha_file),
    ];
    expected.sort();
    assert_eq!(entries, expected);
    assert!(sync(&store, &push_only).await.written.is_empty());
}

/// A dry run reports an uncontested handoff of a trashed document's path exactly as the real
/// push then performs it, and a push compares against the bytes it read during planning.
async fn handoff(url: &str) {
    let store = DbStore::connect(url).await.unwrap();
    let repo = Repo::new();
    let push_only = repo.args(Direction::Push);
    let api = Api::new(&store);
    let tee = doc(&api, "tee", "Tee body.\n").await;
    api.close().await;
    sync(&store, &push_only).await;
    store.trash_doc(tee).await.unwrap();
    fs::rename(repo.work.join("tee.md"), repo.work.join("alpha.md")).unwrap();
    let manifest = repo
        .file(".paraph-sync.json")
        .replace("\"tee.md\"", "\"alpha.md\"");
    repo.write(".paraph-sync.json", &manifest);
    let api = Api::new(&store);
    let alpha = doc(&api, "alpha", "Alpha body.\n").await;
    api.close().await;

    let mut dry = repo.args(Direction::Push);
    dry.dry_run = true;
    let planned = sync(&store, &dry).await;
    assert_eq!(planned.deleted, ["alpha.md"]);
    assert_eq!(planned.written, ["alpha.md"]);
    assert!(planned.skipped.is_empty(), "{planned:?}");
    assert!(repo.file("alpha.md").contains(&tee.to_string()));

    let pushed = sync(&store, &push_only).await;
    assert_eq!(
        (pushed.deleted, pushed.written, pushed.skipped),
        (planned.deleted, planned.written, planned.skipped)
    );
    assert!(repo
        .file("alpha.md")
        .contains(&format!("paraph_id: {alpha}")));
    assert_eq!(repo.status(), "");

    // Planning reads the destination once; an edit after that read is never overwritten.
    store
        .update_doc_meta(alpha, Some("Alpha renamed".into()), None)
        .await
        .unwrap();
    let edited = repo.file("alpha.md") + "\nEdited after planning.\n";
    let report = run_observed(
        &store,
        &Config::default(),
        &push_only,
        &mut |work: &Path| fs::write(work.join("alpha.md"), &edited).unwrap(),
    )
    .await
    .unwrap();
    assert!(report.written.is_empty(), "{report:?}");
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.starts_with("alpha.md: changed while git-sync was running")),
        "{report:?}"
    );
    assert_eq!(repo.file("alpha.md"), edited);
    assert!(repo.file(".paraph-sync.json").contains("\"alpha.md\""));
}
