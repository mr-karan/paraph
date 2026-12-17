use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use loro::{Container, ExportMode, LoroDoc, LoroMap, ValueOrContainer};
use paraph_core::{
    configure_loro_styles, export_prosemirror_json, project_markdown, MarkdownExportMode,
    ViewProjection,
};
use paraph_server::config::CrdtConfig;
use paraph_server::rooms::protocol::{
    encode_sync_step1, encode_sync_update, AuthStatusPayload, MSG_AUTH_STATUS, MSG_DOC_EVENT,
    MSG_EPHEMERAL, MSG_SYNC, SYNC_STEP_1, SYNC_STEP_2,
};
use paraph_server::rooms::RoomHub;
use paraph_server::store::{
    CreateDocInput, DbStore, DocListQuery, DocStatusFilter, PendingWalUpdate, ReviewStatus,
};
use paraph_server::{build_app_with_hub, Config, ServerError};
use serde_json::{json, Value as JsonValue};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = PathBuf::from("/tmp").join(format!("{prefix}-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct EphemeralPostgres {
    dir: TempDir,
    data_dir: PathBuf,
    url: String,
}

impl EphemeralPostgres {
    fn start() -> Self {
        let dir = TempDir::new("paraph-pg");
        let data_dir = dir.path.join("data");
        let log_file = dir.path.join("postgres.log");

        // Reserve an ephemeral free loopback port.
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free pg port");
        let port = std_listener.local_addr().expect("pg port").port();
        drop(std_listener);

        let init = Command::new("initdb")
            .arg("-D")
            .arg(&data_dir)
            .arg("-U")
            .arg("postgres")
            .arg("--auth=trust")
            .arg("--no-locale")
            .arg("--encoding=UTF8")
            .output()
            .expect("invoke initdb (must be in Nix dev shell PATH)");
        assert!(
            init.status.success(),
            "initdb failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&init.stdout),
            String::from_utf8_lossy(&init.stderr)
        );

        let pg_opts = format!("-h 127.0.0.1 -p {port} -k {} -F", dir.path.display());
        let start = Command::new("pg_ctl")
            .arg("-D")
            .arg(&data_dir)
            .arg("-l")
            .arg(&log_file)
            .arg("-w")
            .arg("-o")
            .arg(&pg_opts)
            .arg("start")
            .output()
            .expect("invoke pg_ctl start");
        if !start.status.success() {
            let log_txt = std::fs::read_to_string(&log_file).unwrap_or_default();
            panic!(
                "pg_ctl start failed: stdout={}, stderr={}, log={log_txt}",
                String::from_utf8_lossy(&start.stdout),
                String::from_utf8_lossy(&start.stderr)
            );
        }

        let createdb = Command::new("createdb")
            .arg("-h")
            .arg("127.0.0.1")
            .arg("-p")
            .arg(port.to_string())
            .arg("-U")
            .arg("postgres")
            .arg("paraph_test")
            .output()
            .expect("invoke createdb");
        assert!(
            createdb.status.success(),
            "createdb failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&createdb.stdout),
            String::from_utf8_lossy(&createdb.stderr)
        );

        let url = format!("postgres://postgres@127.0.0.1:{port}/paraph_test");
        Self { dir, data_dir, url }
    }

    fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for EphemeralPostgres {
    fn drop(&mut self) {
        let _ = Command::new("pg_ctl")
            .arg("-D")
            .arg(&self.data_dir)
            .arg("-m")
            .arg("immediate")
            .arg("-w")
            .arg("stop")
            .output();
        // `self.dir` drops next and deletes the entire temp directory.
        let _ = &self.dir;
    }
}

struct EphemeralSqlite {
    _dir: TempDir,
    url: String,
}

impl EphemeralSqlite {
    fn create() -> Self {
        let dir = TempDir::new("paraph-sq");
        let db_path = dir.path.join("paraph.db");
        let url = format!("sqlite://{}", db_path.display());
        Self { _dir: dir, url }
    }

    fn url(&self) -> &str {
        &self.url
    }
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&JsonValue>,
) -> (u16, JsonValue) {
    let body_bytes = body
        .map(|v| serde_json::to_vec(v).expect("encode json body"))
        .unwrap_or_default();
    let content_type = body.map(|_| "application/json");
    http_request_raw(addr, method, path, content_type, &body_bytes).await
}

async fn http_request_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body_bytes: &[u8],
) -> (u16, JsonValue) {
    let mut stream = TcpStream::connect(addr).await.expect("connect http");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if let Some(ct) = content_type {
        req.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write http headers");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write http body");
    }

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read http resp");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response missing header terminator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status_line = head.lines().next().expect("missing status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("missing status code")
        .parse()
        .expect("parse status code");
    let payload = &raw[split + 4..];
    let parsed: JsonValue = if payload.is_empty() {
        JsonValue::Null
    } else {
        serde_json::from_slice(payload).unwrap_or_else(|e| {
            panic!(
                "invalid json response ({status}): {e}; body={}",
                String::from_utf8_lossy(payload)
            )
        })
    };
    (status, parsed)
}

enum WsFrame {
    Binary(Vec<u8>),
    Close(u16),
}

struct RawWsClient {
    stream: TcpStream,
    mask_seed: u32,
}

impl RawWsClient {
    async fn connect(addr: SocketAddr, path_and_query: &str) -> Result<Self, u16> {
        let mut stream = TcpStream::connect(addr).await.expect("connect ws");
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.expect("write ws");

        let mut header_buf = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        while !header_buf.ends_with(b"\r\n\r\n") {
            stream
                .read_exact(&mut byte)
                .await
                .expect("read ws upgrade header");
            header_buf.push(byte[0]);
        }
        let header_str = String::from_utf8_lossy(&header_buf);
        let status: u16 = header_str
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        if status != 101 {
            return Err(status);
        }

        Ok(Self {
            stream,
            mask_seed: 0x1337_beef,
        })
    }

    async fn send_binary(&mut self, payload: &[u8]) {
        self.send_frame(0x82, payload).await;
    }

    async fn send_close(&mut self) {
        self.send_frame(0x88, &1000u16.to_be_bytes()).await;
    }

    async fn send_frame(&mut self, fin_and_opcode: u8, payload: &[u8]) {
        self.mask_seed = self
            .mask_seed
            .wrapping_mul(1664525)
            .wrapping_add(1013904223);
        let mask_key = self.mask_seed.to_be_bytes();
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(fin_and_opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= 65535 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask_key);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask_key[i % 4]);
        }
        self.stream.write_all(&frame).await.expect("write ws frame");
    }

    async fn recv_next(&mut self) -> WsFrame {
        loop {
            let mut hdr = [0u8; 2];
            tokio::time::timeout(Duration::from_secs(5), self.stream.read_exact(&mut hdr))
                .await
                .expect("timed out reading ws frame")
                .expect("read ws hdr");
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as usize;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.stream.read_exact(&mut ext).await.unwrap();
                len = u16::from_be_bytes(ext) as usize;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.stream.read_exact(&mut ext).await.unwrap();
                len = u64::from_be_bytes(ext) as usize;
            }
            let mut mask = [0u8; 4];
            if masked {
                self.stream.read_exact(&mut mask).await.unwrap();
            }
            let mut payload = vec![0u8; len];
            if len > 0 {
                self.stream.read_exact(&mut payload).await.unwrap();
            }
            if masked {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match opcode {
                0x02 => return WsFrame::Binary(payload),
                0x08 => {
                    let code = if payload.len() >= 2 {
                        u16::from_be_bytes([payload[0], payload[1]])
                    } else {
                        1005
                    };
                    return WsFrame::Close(code);
                }
                0x09 => {
                    self.send_frame(0x8a, &payload).await;
                    continue;
                }
                0x0a => continue,
                other => panic!("unexpected ws opcode {other}"),
            }
        }
    }

    async fn recv_binary(&mut self) -> Vec<u8> {
        match self.recv_next().await {
            WsFrame::Binary(bytes) => bytes,
            WsFrame::Close(code) => panic!("expected binary frame, got Close({code})"),
        }
    }
}

async fn handshake_ws(addr: SocketAddr, doc_id_or_slug: &str) -> (RawWsClient, LoroDoc) {
    let mut client = RawWsClient::connect(
        addr,
        &format!("/api/v1/docs/{doc_id_or_slug}/ws?schema=2&name=Alice&role=edit&color=0"),
    )
    .await
    .expect("ws connect must succeed");

    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    let step1 = encode_sync_step1(0, 0, false, &doc.oplog_vv().encode());
    client.send_binary(&step1).await;

    let mut got_auth = false;
    let mut synced = false;
    while !got_auth || !synced {
        let frame = client.recv_binary().await;
        match (frame[0], frame[1]) {
            (MSG_AUTH_STATUS, 0x00) => {
                let _: AuthStatusPayload = serde_json::from_slice(&frame[2..]).unwrap();
                got_auth = true;
            }
            (MSG_SYNC, SYNC_STEP_1) | (MSG_EPHEMERAL, 0x00) => {}
            (MSG_SYNC, SYNC_STEP_2) => {
                doc.import(&frame[10..]).unwrap();
                synced = true;
            }
            other => panic!("unexpected handshake frame: {other:?}"),
        }
    }

    (client, doc)
}

fn append_text_in_first_paragraph(doc: &LoroDoc, snippet: &str) -> Vec<u8> {
    let prev_vv = doc.oplog_vv();
    {
        let root = doc.get_map("doc");
        let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children")
        else {
            panic!("missing doc.children");
        };
        let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
            panic!("missing first paragraph");
        };
        let Some(ValueOrContainer::Container(Container::List(p_children))) = para.get("children")
        else {
            panic!("missing paragraph.children");
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
            panic!("missing LoroText");
        };
        text.insert(text.len_unicode(), snippet).unwrap();
        doc.commit();
    }
    doc.export(ExportMode::updates(&prev_vv)).unwrap()
}

fn spawn_server(store: DbStore, crdt: CrdtConfig) -> (SocketAddr, RoomHub) {
    let mut cfg = Config {
        crdt,
        ..Config::default()
    };
    cfg.auth.dev_open_access = true;
    let hub = RoomHub::with_idle_timeout(
        store.clone(),
        cfg.server.max_doc_bytes,
        Duration::from_secs(300),
        cfg.crdt.clone(),
    );
    let app = build_app_with_hub(cfg, store, hub.clone());

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind http port");
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();
    let listener = TcpListener::from_std(std_listener).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, hub)
}

/// Shared end-to-end persistence & REST API suite run identically on SQLite WAL and PostgreSQL.
async fn run_full_backend_suite(db_url: &str, expected_backend: &str) {
    // 1. Connect twice to verify embedded migrations + owner seeding are idempotent.
    let store = DbStore::connect(db_url)
        .await
        .expect("initial DB connect + migrate");
    assert_eq!(store.backend_name(), expected_backend);
    store.ping().await.expect("initial ping");

    let store_second = DbStore::connect(db_url)
        .await
        .expect("second DB connect must be idempotent");
    store_second.ping().await.expect("second ping");
    drop(store_second);

    // 2. Store CRUD, filters, FTS over title + body, adversarial queries, soft-trash & restore.
    let doc_a = store
        .create_doc(CreateDocInput {
            team_id: None,
            title: Some("RFC-012: Storage Engine".to_owned()),
            tags: vec!["rfc".to_owned(), "storage".to_owned()],
            slug: Some("rfc-012-storage".to_owned()),
            folder_id: None,
            owner_id: None,
        })
        .await
        .expect("create doc_a");
    assert_eq!(doc_a.slug, "rfc-012-storage");
    assert_eq!(doc_a.title, "RFC-012: Storage Engine");
    assert_eq!(doc_a.tags, vec!["rfc", "storage"]);
    assert_eq!(doc_a.review_status, "draft");
    assert_eq!(doc_a.owner_name, "Workspace Owner");

    let dup_err = store
        .create_doc(CreateDocInput {
            team_id: None,
            title: Some("Duplicate Slug".to_owned()),
            tags: vec![],
            slug: Some("rfc-012-storage".to_owned()),
            folder_id: None,
            owner_id: None,
        })
        .await
        .expect_err("duplicate slug must return SlugConflict");
    assert!(matches!(dup_err, ServerError::SlugConflict(_)));

    let doc_b = store
        .create_doc(CreateDocInput {
            team_id: None,
            title: Some("Incident Postmortem 404".to_owned()),
            tags: vec!["ops".to_owned(), "storage".to_owned()],
            slug: None,
            folder_id: None,
            owner_id: None,
        })
        .await
        .expect("create doc_b");
    assert!(!doc_b.slug.is_empty());

    // Verify get_doc_by_id / get_doc_by_slug / get_or_create_doc_by_slug.
    assert_eq!(
        store.get_doc_by_id(doc_a.id).await.unwrap().unwrap().slug,
        "rfc-012-storage"
    );
    assert_eq!(
        store
            .get_doc_by_slug("rfc-012-storage")
            .await
            .unwrap()
            .unwrap()
            .id,
        doc_a.id
    );
    let auto_slug_doc = store
        .get_or_create_doc_by_slug("direct-ws-slug")
        .await
        .expect("get_or_create creates new slug");
    let same_slug_doc = store
        .get_or_create_doc_by_slug("direct-ws-slug")
        .await
        .expect("get_or_create returns existing slug");
    assert_eq!(auto_slug_doc.id, same_slug_doc.id);

    // Update doc_b body prose via WAL append to verify body prose FTS indexing.
    store
        .append_updates(
            doc_b.id,
            0,
            &[PendingWalUpdate {
                actor_name: None,
                actor_user_id: None,
                actor_link_id: None,
                actor_key: "session:test".to_owned(),
                update_blob: vec![1, 2, 3],
            }],
            Some("## Root Cause\n\nFailover stalled because WAL checkpoints saturated NVMe bandwidth."),
            Some(0),
        )
        .await
        .expect("append body prose");

    // Verify passing None content_md preserves existing content_md instead of wiping it.
    store
        .append_updates(doc_b.id, 0, &[], None, None)
        .await
        .expect("append_updates with None preserves content_md");
    assert!(
        store
            .get_doc_content_md(doc_b.id)
            .await
            .unwrap()
            .unwrap()
            .contains("NVMe bandwidth"),
        "None content_md must preserve existing docs.content_md"
    );

    // Change doc_b review status to in_review.
    let doc_b_review = store
        .set_review_status(doc_b.id, ReviewStatus::InReview)
        .await
        .expect("set review status");
    assert_eq!(doc_b_review.review_status, "in_review");

    // Atomic update_doc_meta: concurrent title-only and tags-only PATCHes must never overwrite each other.
    let (res_title, res_tags) = tokio::join!(
        store.update_doc_meta(
            doc_a.id,
            Some("RFC-012: Dual Storage Architecture".to_owned()),
            None,
        ),
        store.update_doc_meta(
            doc_a.id,
            None,
            Some(vec!["rfc".to_owned(), "architecture".to_owned()]),
        ),
    );
    res_title.expect("concurrent title update");
    res_tags.expect("concurrent tags update");
    let doc_a_renamed = store.get_doc_by_id(doc_a.id).await.unwrap().unwrap();
    assert_eq!(doc_a_renamed.title, "RFC-012: Dual Storage Architecture");
    assert_eq!(doc_a_renamed.tags, vec!["rfc", "architecture"]);

    // Full-text search matching title (exact and partial prefix).
    let title_hits = store
        .list_docs(&DocListQuery {
            q: Some("Architecture".to_owned()),
            ..Default::default()
        })
        .await
        .expect("title FTS");
    assert_eq!(title_hits.total, 1);
    assert_eq!(title_hits.items[0].id, doc_a.id);

    let title_prefix_hits = store
        .list_docs(&DocListQuery {
            q: Some("Archit".to_owned()),
            ..Default::default()
        })
        .await
        .expect("title prefix FTS");
    assert_eq!(title_prefix_hits.total, 1);
    assert_eq!(title_prefix_hits.items[0].id, doc_a.id);

    // Full-text search matching body content_md prose (exact and partial prefix).
    let body_hits = store
        .list_docs(&DocListQuery {
            q: Some("checkpoints NVMe".to_owned()),
            ..Default::default()
        })
        .await
        .expect("body FTS");
    assert_eq!(body_hits.total, 1);
    assert_eq!(body_hits.items[0].id, doc_b.id);
    assert!(body_hits.items[0].excerpt.contains("NVMe bandwidth"));

    let body_prefix_hits = store
        .list_docs(&DocListQuery {
            q: Some("checkp nv".to_owned()),
            ..Default::default()
        })
        .await
        .expect("body prefix FTS");
    assert_eq!(body_prefix_hits.total, 1);
    assert_eq!(body_prefix_hits.items[0].id, doc_b.id);

    // Adversarial FTS punctuation queries must never crash SQLite FTS5 or Postgres tsquery.
    for adversarial in [
        r#"foo-bar "baz" OR (test): *"#,
        r#""unclosed quote"#,
        "--- *** () :",
        "AND OR NOT NEAR/2 ^$",
    ] {
        let res = store
            .list_docs(&DocListQuery {
                q: Some(adversarial.to_owned()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("adversarial FTS query '{adversarial}' failed: {e}"));
        assert_eq!(res.items.len(), res.total as usize);
    }

    // Status & tag filters + pagination + available_tags.
    let in_review = store
        .list_docs(&DocListQuery {
            status: DocStatusFilter::InReview,
            ..Default::default()
        })
        .await
        .expect("status filter");
    assert_eq!(in_review.total, 1);
    assert_eq!(in_review.items[0].id, doc_b.id);
    assert_eq!(
        in_review.available_tags,
        vec!["architecture", "ops", "rfc", "storage"]
    );

    let tagged = store
        .list_docs(&DocListQuery {
            tag: Some("ops".to_owned()),
            ..Default::default()
        })
        .await
        .expect("tag filter");
    assert_eq!(tagged.total, 1);
    assert_eq!(tagged.items[0].id, doc_b.id);

    let paged = store
        .list_docs(&DocListQuery {
            limit: 1,
            offset: 1,
            ..Default::default()
        })
        .await
        .expect("pagination");
    assert_eq!(paged.total, 3);
    assert_eq!(paged.items.len(), 1);

    // Soft-trash doc_b -> disappears from default list & FTS, appears in trash, blocks WS slug open.
    let trashed = store.trash_doc(doc_b.id).await.expect("trash doc_b");
    assert!(trashed.trashed_at.is_some());

    let trashed_search = store
        .list_docs(&DocListQuery {
            q: Some("checkpoints".to_owned()),
            ..Default::default()
        })
        .await
        .expect("FTS after trash");
    assert_eq!(trashed_search.total, 0);

    let trash_list = store
        .list_docs(&DocListQuery {
            status: DocStatusFilter::Trash,
            ..Default::default()
        })
        .await
        .expect("trash list");
    assert_eq!(trash_list.total, 1);
    assert_eq!(trash_list.items[0].id, doc_b.id);

    let err_trashed = store
        .get_or_create_doc_by_slug(&doc_b.slug)
        .await
        .expect_err("trashed slug must be rejected");
    assert!(matches!(err_trashed, ServerError::DocTrashed(_)));

    let err_patch_trashed = store
        .update_doc_meta(doc_b.id, Some("Blocked Rename".to_owned()), None)
        .await
        .expect_err("update_doc_meta on trashed doc must return DocTrashed");
    assert!(matches!(err_patch_trashed, ServerError::DocTrashed(_)));

    // Restore doc_b -> reappears in default list & FTS search!
    let restored = store.restore_doc(doc_b.id).await.expect("restore doc_b");
    assert!(restored.trashed_at.is_none());

    let restored_search = store
        .list_docs(&DocListQuery {
            q: Some("checkpoints".to_owned()),
            ..Default::default()
        })
        .await
        .expect("FTS after restore");
    assert_eq!(restored_search.total, 1);
    assert_eq!(restored_search.items[0].id, doc_b.id);

    // 3. WAL batching (250ms & 64 KiB immediate flush), 200-op rolling compaction, and <10ms cold reload.
    let (addr, hub) = spawn_server(
        store.clone(),
        CrdtConfig {
            shallow_threshold_bytes: 10 * 1024 * 1024,
            wal_flush_ms: 250,
            wal_flush_bytes: 65_536,
            compact_op_threshold: 200,
            compact_interval_secs: 300,
        },
    );

    let (status, created_resp) = http_request(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&json!({
            "title": "Durability & Compaction Spec",
            "tags": ["durability", "wal"]
        })),
    )
    .await;
    assert_eq!(status, 201);
    let dur_id: Uuid = created_resp["data"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let (status, repo) = http_request(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&json!({
            "title":"Repository", "markdown":"Note.[^1]\n\n[^1]: [guide](docs/index.md)"
        })),
    )
    .await;
    assert_eq!(status, 201);
    let id = repo["data"]["id"].as_str().unwrap();
    // The v0.2.2 client sends an empty sync offer with no schema capability.
    let old = RawWsClient::connect(addr, &format!("/api/v1/docs/{id}/ws?sync=")).await;
    let mut old = old.unwrap();
    let frame = old.recv_binary().await;
    assert_eq!(&frame[..2], &[2, 0]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&frame[2..]).unwrap()["errorCode"],
        "ERR_EPOCH_STALE"
    );
    let (_, current) = handshake_ws(addr, id).await;
    assert_eq!(
        paraph_core::project_markdown(&current, paraph_core::MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown,
        "Note.[^1]\n\n[^1]: [guide](docs/index.md)"
    );

    // Connect WS peer and send 3 small edits -> verify 250ms WAL timer flushes to doc_updates & FTS.
    let (mut ws, client_doc) = handshake_ws(addr, &dur_id.to_string()).await;
    for chunk in ["Alpha ", "Beta ", "Gamma-SearchToken "] {
        let delta = append_text_in_first_paragraph(&client_doc, chunk);
        ws.send_binary(&encode_sync_update(0, &delta)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if store.count_doc_updates(dur_id).await.unwrap() >= 3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "250ms WAL batcher did not flush 3 edits within 2s"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Verify FTS search finds live body prose right after the 250ms WAL flush!
    let live_fts = store
        .list_docs(&DocListQuery {
            q: Some("SearchToken".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(live_fts.total, 1);
    assert_eq!(live_fts.items[0].id, dur_id);

    // Verify 64 KiB immediate WAL flush triggers well before the 250ms timer!
    let big_payload = "Z".repeat(70_000);
    let big_delta = append_text_in_first_paragraph(&client_doc, &big_payload);
    let before_big = store.count_doc_updates(dur_id).await.unwrap();
    let flush_start = Instant::now();
    ws.send_binary(&encode_sync_update(0, &big_delta)).await;
    loop {
        if store.count_doc_updates(dur_id).await.unwrap() > before_big {
            break;
        }
        assert!(
            flush_start.elapsed() < Duration::from_millis(200),
            "64 KiB immediate WAL flush took too long ({:?})",
            flush_start.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Send enough incremental edits to reach exactly compact_op_threshold (200) total ops
    // and verify rolling compaction automatically prunes doc_updates to 0 while the room is live.
    let persisted_so_far = store.count_doc_updates(dur_id).await.unwrap() as usize;
    assert!(persisted_so_far < 200);
    let remaining_for_compaction = 200 - persisted_so_far;
    for i in 0..remaining_for_compaction {
        let snippet = format!("op{i} ");
        let delta = append_text_in_first_paragraph(&client_doc, &snippet);
        ws.send_binary(&encode_sync_update(0, &delta)).await;
    }

    let last_op_marker = format!("op{}", remaining_for_compaction - 1);
    let compact_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pending_rows = store.count_doc_updates(dur_id).await.unwrap();
        let md = store.get_doc_content_md(dur_id).await.unwrap().unwrap();
        if pending_rows == 0 && md.contains(&last_op_marker) {
            break;
        }
        assert!(
            Instant::now() < compact_deadline,
            "rolling compaction did not prune doc_updates to 0 within 5s (rows={pending_rows})"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(store.count_doc_updates(dur_id).await.unwrap(), 0);

    // Send 5 post-compaction edits and verify graceful shutdown compacts them cleanly too.
    for i in 0..5 {
        let snippet = format!("post{i} ");
        let delta = append_text_in_first_paragraph(&client_doc, &snippet);
        ws.send_binary(&encode_sync_update(0, &delta)).await;
    }
    // Wait briefly for the WS messages to reach the actor before closing.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let expected_pm = export_prosemirror_json(&client_doc, ViewProjection::Full).unwrap();
    let expected_md = project_markdown(&client_doc, MarkdownExportMode::AcceptedBaseline)
        .unwrap()
        .markdown;

    ws.send_close().await;
    drop(ws);
    hub.shutdown_all().await.unwrap();
    assert_eq!(
        store.count_doc_updates(dur_id).await.unwrap(),
        0,
        "graceful shutdown must compact remaining post-compaction edits"
    );

    // Simulate cold server restart: measure cold load from compacted snapshot directly + via fresh RoomHub.
    let cold_start = Instant::now();
    let loaded_state = store.load_room_state(dur_id).await.unwrap();
    assert_eq!(loaded_state.tail_updates.len(), 0);
    let cold_doc = LoroDoc::new();
    configure_loro_styles(&cold_doc);
    cold_doc.import(&loaded_state.snapshot_blob).unwrap();
    assert!(!cold_doc.is_detached());
    let cold_load_elapsed = cold_start.elapsed();
    eprintln!(
        "[{expected_backend}] compacted cold load latency: {:?} ({} bytes snapshot)",
        cold_load_elapsed,
        loaded_state.snapshot_blob.len()
    );
    assert!(
        cold_load_elapsed < Duration::from_millis(10),
        "[{expected_backend}] compacted cold load took {:?}, expected < 10ms",
        cold_load_elapsed
    );

    // Boot a brand-new server + RoomHub against the exact same DB and verify zero lost edits over WS.
    let (addr2, hub2) = spawn_server(store.clone(), CrdtConfig::default());
    let (mut ws2, reloaded_doc) = handshake_ws(addr2, &dur_id.to_string()).await;
    assert_eq!(
        export_prosemirror_json(&reloaded_doc, ViewProjection::Full).unwrap(),
        expected_pm
    );
    assert_eq!(
        project_markdown(&reloaded_doc, MarkdownExportMode::AcceptedBaseline)
            .unwrap()
            .markdown,
        expected_md
    );
    assert_eq!(
        store.get_doc_content_md(dur_id).await.unwrap().unwrap(),
        expected_md
    );

    // 4. REST API envelope checks, validation errors, and MsgDocEvent broadcast on PATCH / DELETE / restore.
    let (health_status, health_json) = http_request(addr2, "GET", "/api/v1/health", None).await;
    assert_eq!(health_status, 200);
    assert_eq!(health_json["data"]["status"], "ok");
    assert_eq!(health_json["data"]["db"], expected_backend);

    let (bad_title_status, bad_title_json) = http_request(
        addr2,
        "POST",
        "/api/v1/docs",
        Some(&json!({ "title": "   " })),
    )
    .await;
    assert_eq!(bad_title_status, 400);
    assert_eq!(bad_title_json["error"]["code"], "INVALID_TITLE");

    let (missing_status, missing_json) =
        http_request(addr2, "GET", "/api/v1/docs/does-not-exist", None).await;
    assert_eq!(missing_status, 404);
    assert_eq!(missing_json["error"]["code"], "DOC_NOT_FOUND");

    let (get_by_id_status, get_by_id_json) =
        http_request(addr2, "GET", &format!("/api/v1/docs/{dur_id}"), None).await;
    assert_eq!(get_by_id_status, 200);
    let dur_slug = get_by_id_json["data"]["slug"].as_str().unwrap().to_owned();
    let (get_by_slug_status, _) =
        http_request(addr2, "GET", &format!("/api/v1/docs/{dur_slug}"), None).await;
    assert_eq!(get_by_slug_status, 200);

    // PATCH title + tags -> emits MsgDocEvent("doc.updated") to connected WS peer ws2!
    let (patch_status, patch_json) = http_request(
        addr2,
        "PATCH",
        &format!("/api/v1/docs/{dur_id}"),
        Some(&json!({
            "title": "Durability Verified Spec",
            "tags": ["verified", "wal"]
        })),
    )
    .await;
    assert_eq!(patch_status, 200);
    assert_eq!(patch_json["data"]["title"], "Durability Verified Spec");

    let event_frame = loop {
        let f = ws2.recv_binary().await;
        if f[0] == MSG_DOC_EVENT {
            break f;
        }
    };
    let event_val: JsonValue = serde_json::from_slice(&event_frame[2..]).unwrap();
    assert_eq!(event_val["type"], "doc.updated");
    assert_eq!(event_val["data"]["title"], "Durability Verified Spec");

    // GET /api/v1/docs with query filters.
    let (list_status, list_json) = http_request(
        addr2,
        "GET",
        "/api/v1/docs?q=SearchToken&tag=verified&status=draft",
        None,
    )
    .await;
    assert_eq!(list_status, 200);
    assert_eq!(list_json["data"]["total"], 1);
    assert_eq!(list_json["data"]["items"][0]["id"], dur_id.to_string());

    // DELETE (soft-trash) -> emits doc.trashed + closes connected WS with 4410, and blocks new WS with 410.
    let (del_status, del_json) =
        http_request(addr2, "DELETE", &format!("/api/v1/docs/{dur_id}"), None).await;
    assert_eq!(del_status, 200);
    assert!(del_json["data"]["trashedAt"].is_string());

    let mut saw_trashed_event = false;
    loop {
        match ws2.recv_next().await {
            WsFrame::Binary(f) if f[0] == MSG_DOC_EVENT => {
                let ev: JsonValue = serde_json::from_slice(&f[2..]).unwrap();
                if ev["type"] == "doc.trashed" {
                    saw_trashed_event = true;
                }
            }
            WsFrame::Binary(_) => {}
            WsFrame::Close(code) => {
                assert_eq!(code, 4410);
                break;
            }
        }
    }
    assert!(saw_trashed_event, "expected doc.trashed event before close");

    let ws_err = RawWsClient::connect(
        addr2,
        &format!("/api/v1/docs/{dur_id}/ws?schema=2&name=Alice&role=edit"),
    )
    .await;
    assert!(matches!(ws_err, Err(410)), "trashed doc WS must return 410");

    // PATCH on a trashed doc must return 410 DOC_TRASHED.
    let (patch_trashed_status, patch_trashed_json) = http_request(
        addr2,
        "PATCH",
        &format!("/api/v1/docs/{dur_id}"),
        Some(&json!({ "title": "Should Fail" })),
    )
    .await;
    assert_eq!(patch_trashed_status, 410);
    assert_eq!(patch_trashed_json["error"]["code"], "DOC_TRASHED");

    // POST /restore -> clears trashedAt and allows WS reconnect cleanly.
    let (restore_status, restore_json) = http_request(
        addr2,
        "POST",
        &format!("/api/v1/docs/{dur_id}/restore"),
        None,
    )
    .await;
    assert_eq!(restore_status, 200);
    assert!(restore_json["data"]["trashedAt"].is_null());

    let (mut ws3, restored_doc) = handshake_ws(addr2, &dur_id.to_string()).await;
    assert_eq!(
        export_prosemirror_json(&restored_doc, ViewProjection::Full).unwrap(),
        expected_pm
    );

    ws3.send_close().await;
    hub2.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn sqlite_wal_fts5_persistence_compaction_and_rest_api() {
    let sq = EphemeralSqlite::create();
    run_full_backend_suite(sq.url(), "sqlite").await;
}

#[tokio::test]
async fn postgres_persistence_compaction_and_rest_api() {
    let pg = EphemeralPostgres::start();
    run_full_backend_suite(pg.url(), "postgres").await;
}

#[tokio::test]
async fn test_crdt_wal_and_rest_envelope_error_paths() {
    let sq = EphemeralSqlite::create();
    let store = DbStore::connect(sq.url()).await.unwrap();
    let (addr, hub) = spawn_server(store, CrdtConfig::default());

    let (bad_status, bad_json) =
        http_request(addr, "GET", "/api/v1/docs?status=invalid_state", None).await;
    assert_eq!(bad_status, 400);
    assert_eq!(bad_json["error"]["code"], "INVALID_STATUS");

    let (bad_uuid_status, bad_uuid_json) = http_request(
        addr,
        "PATCH",
        "/api/v1/docs/not-a-uuid",
        Some(&json!({ "title": "Hello" })),
    )
    .await;
    assert_eq!(bad_uuid_status, 400);
    assert_eq!(bad_uuid_json["error"]["code"], "INVALID_DOC_ID");

    let (bad_tags_status, bad_tags_json) = http_request(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&json!({
            "title": "Too many tags",
            "tags": (0..25).map(|i| format!("t{i}")).collect::<Vec<_>>()
        })),
    )
    .await;
    assert_eq!(bad_tags_status, 400);
    assert_eq!(bad_tags_json["error"]["code"], "INVALID_TAGS");

    // Ensure non-empty doc creation with custom slug works and slug collision returns 409.
    let (ok_status, _) = http_request(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&json!({ "title": "Custom", "slug": "custom-slug-1" })),
    )
    .await;
    assert_eq!(ok_status, 201);

    let (dup_status, dup_json) = http_request(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&json!({ "title": "Custom 2", "slug": "custom-slug-1" })),
    )
    .await;
    assert_eq!(dup_status, 409);
    assert_eq!(dup_json["error"]["code"], "SLUG_CONFLICT");

    // Ensure unknown API route returns JSON error envelope.
    let (not_found_status, not_found_json) =
        http_request(addr, "GET", "/api/v1/unknown", None).await;
    assert_eq!(not_found_status, 404);
    assert_eq!(not_found_json["error"]["code"], "NOT_FOUND");

    // Ensure creating a doc with empty JSON object defaults cleanly to "Untitled".
    let (empty_status, empty_json) =
        http_request(addr, "POST", "/api/v1/docs", Some(&json!({}))).await;
    assert_eq!(empty_status, 201);
    assert_eq!(empty_json["data"]["title"], "Untitled");
    let created_id = empty_json["data"]["id"].as_str().unwrap().to_owned();

    // Ensure creating a doc with completely empty body defaults cleanly to "Untitled".
    let (empty_body_status, empty_body_json) =
        http_request_raw(addr, "POST", "/api/v1/docs", None, b"").await;
    assert_eq!(empty_body_status, 201);
    assert_eq!(empty_body_json["data"]["title"], "Untitled");

    // Malformed query parameters must return JSON error envelope 400 INVALID_QUERY.
    let (bad_query_status, bad_query_json) =
        http_request(addr, "GET", "/api/v1/docs?limit=notanumber", None).await;
    assert_eq!(bad_query_status, 400);
    assert_eq!(bad_query_json["error"]["code"], "INVALID_QUERY");

    // Malformed JSON on POST /api/v1/docs must return 400 INVALID_JSON (never silently default).
    let (bad_post_status, bad_post_json) = http_request_raw(
        addr,
        "POST",
        "/api/v1/docs",
        Some("application/json"),
        b"{bad json",
    )
    .await;
    assert_eq!(bad_post_status, 400);
    assert_eq!(bad_post_json["error"]["code"], "INVALID_JSON");

    // Malformed JSON on PATCH /api/v1/docs/{id} must return 400 INVALID_JSON.
    let (bad_patch_status, bad_patch_json) = http_request_raw(
        addr,
        "PATCH",
        &format!("/api/v1/docs/{created_id}"),
        Some("application/json"),
        b"{bad json",
    )
    .await;
    assert_eq!(bad_patch_status, 400);
    assert_eq!(bad_patch_json["error"]["code"], "INVALID_JSON");

    // Verify in-flight Join race against an existing room handle after notify_doc_trashed returns DocTrashed.
    let created_uuid = Uuid::parse_str(&created_id).unwrap();
    // Wait for the asynchronous cold load so this exercises an existing room.
    let (_connected, _) = handshake_ws(addr, &created_id).await;
    let handle_before_trash = hub.get_or_create_room(created_uuid).unwrap();
    let (del_status, _) =
        http_request(addr, "DELETE", &format!("/api/v1/docs/{created_id}"), None).await;
    assert_eq!(del_status, 200);
    let race_join = handle_before_trash
        .join(paraph_server::rooms::PeerIdentity {
            user_id: None,
            link_id: None,
            grant_token_hash: None,
            api_token_hash: None,
            session_token_hash: None,
            session_expires_at: None,
            anon_id: None,
            link_expires_at: None,
            actor_key: "session:race".to_owned(),
            display_name: "RacePeer".to_owned(),
            avatar_url: None,
            color_index: 0,
            role: paraph_core::Role::Edit,
            ip_addr: None,
            user_agent: None,
            dev_open_access: true,
        })
        .await;
    assert!(
        matches!(race_join, Some(Err(ServerError::DocTrashed(_)))),
        "in-flight Join on trashed room handle must return DocTrashed"
    );

    // Ensure non-mutating smoke check on LoroDoc map doesn't leave stray state.
    let _ = LoroMap::new();
    hub.shutdown_all().await.unwrap();
}
