use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use loro::awareness::EphemeralStore;
use loro::{
    Container, ContainerID, ContainerTrait, ExportMode, LoroDoc, LoroList, LoroMap, LoroText,
    LoroValue, ToJson, ValueOrContainer, VersionVector,
};
use paraph_core::{
    build_suggest_format_edit, build_suggest_text_edit, configure_loro_styles,
    export_prosemirror_json, withdraw_own_suggestion, FormatOp, Role, SuggestCoalesceContext,
    VerifiedActor, ViewProjection,
};
use paraph_server::rooms::protocol::{
    encode_ephemeral, encode_sync_step1, encode_sync_step2, encode_sync_update, AuthStatusPayload,
    MSG_AUTH_STATUS, MSG_EPHEMERAL, MSG_SYNC, SYNC_COMMITTED, SYNC_INITIAL_OFFER_ACCEPTED,
    SYNC_STEP_1, SYNC_STEP_2, SYNC_UPDATE,
};
use paraph_server::rooms::RoomHub;
use paraph_server::{build_app, build_app_with_hub, Config, DbStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn spawn_test_server_with_config(mut cfg: Config) -> SocketAddr {
    cfg.auth.dev_open_access = true;
    let store = DbStore::connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    let (app, _hub) = build_app(cfg, store);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

async fn spawn_test_server() -> SocketAddr {
    spawn_test_server_with_config(Config::default()).await
}

enum WsFrame {
    Binary(Vec<u8>),
    Close(u16, String),
}

struct RawWsClient {
    stream: TcpStream,
    mask_seed: u32,
}

impl RawWsClient {
    async fn connect(addr: SocketAddr, path_and_query: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.expect("connect test server");
        // RFC 6455 Section 1.3 fixed handshake key/accept vector.
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .expect("write upgrade");

        let mut header_buf = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        while !header_buf.ends_with(b"\r\n\r\n") {
            stream
                .read_exact(&mut byte)
                .await
                .expect("read upgrade header");
            header_buf.push(byte[0]);
            assert!(header_buf.len() < 8192, "HTTP response header too large");
        }
        let header_str = String::from_utf8_lossy(&header_buf);
        assert!(
            header_str.starts_with("HTTP/1.1 101"),
            "expected 101 Switching Protocols, got: {header_str}"
        );
        assert!(
            header_str
                .to_ascii_lowercase()
                .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
            "missing valid RFC 6455 Sec-WebSocket-Accept header: {header_str}"
        );

        Self {
            stream,
            mask_seed: 0x9e37_79b9,
        }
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
                .expect("timed out waiting for ws frame")
                .expect("read ws frame header");

            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as usize;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.stream
                    .read_exact(&mut ext)
                    .await
                    .expect("read 16-bit len");
                len = u16::from_be_bytes(ext) as usize;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.stream
                    .read_exact(&mut ext)
                    .await
                    .expect("read 64-bit len");
                len = u64::from_be_bytes(ext) as usize;
            }

            let mut mask = [0u8; 4];
            if masked {
                self.stream.read_exact(&mut mask).await.expect("read mask");
            }

            let mut payload = vec![0u8; len];
            if len > 0 {
                self.stream
                    .read_exact(&mut payload)
                    .await
                    .expect("read payload");
            }
            if masked {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }

            match opcode {
                0x02 if payload.starts_with(&[MSG_SYNC, SYNC_COMMITTED]) => continue,
                0x02 => return WsFrame::Binary(payload),
                0x08 => {
                    let code = if payload.len() >= 2 {
                        u16::from_be_bytes([payload[0], payload[1]])
                    } else {
                        1005
                    };
                    let reason =
                        String::from_utf8(payload.get(2..).unwrap_or_default().to_vec()).unwrap();
                    return WsFrame::Close(code, reason);
                }
                0x09 => {
                    // Reply to server Ping automatically.
                    self.send_frame(0x8a, &payload).await;
                    continue;
                }
                0x0a => continue,
                other => panic!("unexpected ws opcode {other}"),
            }
        }
    }

    /// Waits up to `wait` for a frame to start arriving. Peeking leaves the stream intact on timeout.
    async fn try_recv_binary(&mut self, wait: Duration) -> Option<Vec<u8>> {
        let mut probe = [0u8; 1];
        match tokio::time::timeout(wait, self.stream.peek(&mut probe)).await {
            Ok(Ok(n)) if n > 0 => Some(self.recv_binary().await),
            Ok(_) => panic!("socket closed while waiting for a frame"),
            Err(_) => None,
        }
    }

    async fn recv_binary(&mut self) -> Vec<u8> {
        match self.recv_next().await {
            WsFrame::Binary(bytes) => bytes,
            WsFrame::Close(code, _) => panic!("expected binary frame, got Close({code})"),
        }
    }
}

async fn handshake_peer_in_doc(
    addr: SocketAddr,
    doc_id: &str,
    query: &str,
) -> (RawWsClient, AuthStatusPayload, LoroDoc) {
    handshake_peer_with_presence(addr, doc_id, query, None).await
}

/// Like `handshake_peer_in_doc`, applying any presence frames received during the handshake.
async fn handshake_peer_with_presence(
    addr: SocketAddr,
    doc_id: &str,
    query: &str,
    presence: Option<&EphemeralStore>,
) -> (RawWsClient, AuthStatusPayload, LoroDoc) {
    let mut client =
        RawWsClient::connect(addr, &format!("/api/v1/docs/{doc_id}/ws?schema=2&{query}")).await;

    let doc = LoroDoc::new();
    configure_loro_styles(&doc);

    // Send client SyncStep1 immediately.
    let step1_out = encode_sync_step1(0, 0, false, &doc.oplog_vv().encode());
    client.send_binary(&step1_out).await;

    let mut auth_opt: Option<AuthStatusPayload> = None;
    let mut synced = false;

    while auth_opt.is_none() || !synced {
        let frame = client.recv_binary().await;
        match (frame[0], frame[1]) {
            (MSG_AUTH_STATUS, 0x00) => {
                let parsed: AuthStatusPayload =
                    serde_json::from_slice(&frame[2..]).expect("parse MsgAuthStatus");
                auth_opt = Some(parsed);
            }
            (MSG_SYNC, SYNC_STEP_1) => {
                // Initial server SyncStep1.
            }
            (MSG_SYNC, SYNC_STEP_2) => {
                doc.import(&frame[10..]).expect("import SyncStep2");
                synced = true;
            }
            (MSG_EPHEMERAL, 0x00) => {
                if let Some(store) = presence {
                    store
                        .apply(&frame[2..])
                        .expect("apply presence during handshake");
                }
            }
            other => panic!("unexpected frame during handshake: {other:?}"),
        }
    }

    (client, auth_opt.unwrap(), doc)
}

async fn handshake_peer(
    addr: SocketAddr,
    query: &str,
) -> (RawWsClient, AuthStatusPayload, LoroDoc) {
    handshake_peer_in_doc(addr, "test-doc", query).await
}

async fn open_with_sync_offer(
    addr: SocketAddr,
    step1: Option<&[u8]>,
) -> (RawWsClient, AuthStatusPayload, VersionVector, Vec<u8>) {
    let encoded = step1.map_or(String::new(), |frame| STANDARD_NO_PAD.encode(frame));
    let query = encoded.replace('+', "%2B").replace('/', "%2F");
    let mut ws = RawWsClient::connect(
        addr,
        &format!("/api/v1/docs/test-doc/ws?schema=2&sync={query}"),
    )
    .await;
    let welcome = ws.recv_binary().await;
    assert_eq!(welcome[..2], [MSG_AUTH_STATUS, 0]);
    let auth = serde_json::from_slice(&welcome[2..]).unwrap();
    let step1 = ws.recv_binary().await;
    assert_eq!(step1[..2], [MSG_SYNC, SYNC_STEP_1]);
    assert_ne!(
        step1[18] & SYNC_INITIAL_OFFER_ACCEPTED,
        0,
        "server accepted the upgrade offer"
    );
    let server_vv = VersionVector::decode(&step1[19..]).unwrap();
    let step2 = ws.recv_binary().await;
    assert_eq!(step2[..2], [MSG_SYNC, SYNC_STEP_2]);
    (ws, auth, server_vv, step2[10..].to_vec())
}

#[tokio::test]
async fn fresh_upgrade_receives_welcome_and_snapshot_without_client_step1() {
    let addr = spawn_test_server().await;
    let (_ws, auth, server_vv, snapshot) = open_with_sync_offer(addr, None).await;

    assert!(auth.can_edit);
    let metadata = LoroDoc::decode_import_blob_meta(&snapshot, true).unwrap();
    assert!(metadata.mode.is_snapshot());
    let doc = LoroDoc::new();
    doc.import(&snapshot).unwrap();
    assert_eq!(first_text_cid(&doc).0.to_string(), "");
    assert_eq!(doc.oplog_vv(), server_vv);
}

#[tokio::test]
async fn upgrade_with_partial_history_receives_only_missing_ops() {
    let addr = spawn_test_server().await;
    let (mut writer, _, writer_doc) = handshake_peer(addr, "name=Writer").await;
    let (mut reader, auth, reader_doc) = handshake_peer(addr, "name=Reader").await;
    let (writer_text, _) = first_text_cid(&writer_doc);

    let initial_vv = writer_doc.oplog_vv();
    writer_text.insert(0, "Cached").unwrap();
    let cached = writer_doc.export(ExportMode::updates(&initial_vv)).unwrap();
    writer
        .send_binary(&encode_sync_update(auth.snapshot_epoch, &cached))
        .await;
    reader_doc
        .import(&recv_next_sync_update(&mut reader).await)
        .unwrap();
    let cached_vv = reader_doc.oplog_vv();

    writer_text.insert(6, " and current").unwrap();
    let update = writer_doc.export(ExportMode::updates(&cached_vv)).unwrap();
    writer
        .send_binary(&encode_sync_update(auth.snapshot_epoch, &update))
        .await;
    recv_next_sync_update(&mut reader).await;
    reader.send_close().await;

    let offer = encode_sync_step1(
        auth.snapshot_epoch,
        auth.restore_epoch,
        false,
        &cached_vv.encode(),
    );
    let (_ws, _, server_vv, delta) = open_with_sync_offer(addr, Some(&offer)).await;
    let metadata = LoroDoc::decode_import_blob_meta(&delta, true).unwrap();
    assert!(!metadata.mode.is_snapshot());
    assert_eq!(metadata.partial_start_vv.len(), 1);
    assert_eq!(
        metadata.partial_start_vv.get(&writer_doc.peer_id()),
        cached_vv.get(&writer_doc.peer_id()),
    );

    reader_doc.import(&delta).unwrap();
    assert_eq!(
        first_text_cid(&reader_doc).0.to_string(),
        "Cached and current"
    );
    assert_eq!(reader_doc.oplog_vv(), server_vv);
}

#[tokio::test]
async fn upgrade_after_offline_edits_syncs_both_directions() {
    let addr = spawn_test_server().await;
    let (mut online, _, online_doc) = handshake_peer(addr, "name=Online").await;
    let (mut offline, auth, offline_doc) = handshake_peer(addr, "name=Offline").await;
    let base = online_doc.oplog_vv();
    let (online_text, _) = first_text_cid(&online_doc);
    let (offline_text, _) = first_text_cid(&offline_doc);

    online_text.insert(0, "middle").unwrap();
    let seed = online_doc.export(ExportMode::updates(&base)).unwrap();
    online
        .send_binary(&encode_sync_update(auth.snapshot_epoch, &seed))
        .await;
    offline_doc
        .import(&recv_next_sync_update(&mut offline).await)
        .unwrap();
    offline.send_close().await;

    let (mut observer, _, observed_doc) = handshake_peer(addr, "name=Observer").await;
    let remote_base = online_doc.oplog_vv();
    online_text.insert(6, " remote").unwrap();
    let remote = online_doc
        .export(ExportMode::updates(&remote_base))
        .unwrap();
    online
        .send_binary(&encode_sync_update(auth.snapshot_epoch, &remote))
        .await;
    observed_doc
        .import(&recv_next_sync_update(&mut observer).await)
        .unwrap();
    assert_eq!(first_text_cid(&observed_doc).0.to_string(), "middle remote");

    offline_text.insert(0, "offline ").unwrap();
    offline_doc.commit();
    let offer = encode_sync_step1(
        auth.snapshot_epoch,
        auth.restore_epoch,
        true,
        &offline_doc.oplog_vv().encode(),
    );
    let (mut reconnected, auth, server_vv, delta) = open_with_sync_offer(addr, Some(&offer)).await;
    assert_eq!(server_vv, online_doc.oplog_vv());
    let queued = offline_doc.export(ExportMode::updates(&server_vv)).unwrap();
    reconnected
        .send_binary(&encode_sync_step2(auth.snapshot_epoch, &queued))
        .await;
    offline_doc.import(&delta).unwrap();
    online_doc
        .import(&recv_next_sync_update(&mut online).await)
        .unwrap();

    assert_eq!(offline_text.to_string(), "offline middle remote");
    assert_eq!(online_text.to_string(), "offline middle remote");
    assert_eq!(online_doc.oplog_vv(), offline_doc.oplog_vv());
}

#[tokio::test]
async fn legacy_socket_syncs_after_the_client_sends_step1() {
    let addr = spawn_test_server().await;
    let mut ws = RawWsClient::connect(addr, "/api/v1/docs/test-doc/ws?schema=2").await;
    assert_eq!(ws.recv_binary().await[..2], [MSG_AUTH_STATUS, 0]);
    let server_step1 = ws.recv_binary().await;
    assert_eq!(server_step1[..2], [MSG_SYNC, SYNC_STEP_1]);
    assert_eq!(server_step1[18], 0x04);

    let doc = LoroDoc::new();
    ws.send_binary(&encode_sync_step1(0, 0, false, &doc.oplog_vv().encode()))
        .await;
    let mut state = ws.recv_binary().await;
    while state.starts_with(&[MSG_EPHEMERAL, 0]) {
        state = ws.recv_binary().await;
    }
    assert_eq!(state[..2], [MSG_SYNC, SYNC_STEP_2]);
    doc.import(&state[10..]).unwrap();
    assert_eq!(first_text_cid(&doc).0.to_string(), "");
    assert_eq!(
        doc.oplog_vv(),
        VersionVector::decode(&server_step1[19..]).unwrap()
    );
}

#[tokio::test]
async fn spa_fallback_and_csp_headers_are_served() {
    let addr = spawn_test_server().await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET /d/spike HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).await.unwrap();
    let text = String::from_utf8_lossy(&raw_resp);

    assert!(text.starts_with("HTTP/1.1 200 OK"), "got: {text}");
    let lower = text.to_ascii_lowercase();
    assert!(lower.contains("content-security-policy:"));
    assert!(lower.contains("'wasm-unsafe-eval'"));
    assert!(lower.contains("connect-src 'self' ws: wss:"));
    assert!(lower.contains("x-content-type-options: nosniff"));
    assert!(text.contains("<div id=\"app\"></div>"));
}

#[tokio::test]
async fn binary_ws_sync_readonly_gate_and_schema_rejection() {
    let addr = spawn_test_server().await;

    let (mut alice_ws, alice_auth, alice_doc) =
        handshake_peer(addr, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, bob_doc) = handshake_peer(addr, "name=Bob&role=edit&color=1").await;

    assert_ne!(alice_auth.ephemeral_key, bob_auth.ephemeral_key);

    // Alice types into the canonical initial paragraph.
    let prev_vv = alice_doc.oplog_vv();
    {
        let root = alice_doc.get_map("doc");
        let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children")
        else {
            panic!("missing doc.children");
        };
        let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
            panic!("missing initial paragraph");
        };
        let Some(ValueOrContainer::Container(Container::List(p_children))) = para.get("children")
        else {
            panic!("missing paragraph.children");
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
            panic!("missing initial LoroText");
        };
        text.insert(0, "Synced over binary WS").unwrap();
        alice_doc.commit();
    }
    let delta = alice_doc.export(ExportMode::updates(&prev_vv)).unwrap();
    alice_ws.send_binary(&encode_sync_update(0, &delta)).await;

    // Bob receives Alice's incremental update and converges identically.
    let bob_rx = bob_ws.recv_binary().await;
    assert_eq!(bob_rx[0], MSG_SYNC);
    assert_eq!(bob_rx[1], SYNC_UPDATE);
    bob_doc.import(&bob_rx[10..]).unwrap();

    let alice_pm = export_prosemirror_json(&alice_doc, ViewProjection::Full).unwrap();
    let bob_pm = export_prosemirror_json(&bob_doc, ViewProjection::Full).unwrap();
    assert_eq!(alice_pm, bob_pm);
    assert!(String::from_utf8_lossy(&bob_pm).contains("Synced over binary WS"));

    // View-role client cannot push CRDT updates and gets ERR_READ_ONLY.
    let (mut viewer_ws, _, viewer_doc) =
        handshake_peer(addr, "name=Mallory&role=view&color=3").await;
    let v_prev = viewer_doc.oplog_vv();
    {
        let root = viewer_doc.get_map("doc");
        if let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children") {
            let p = children.push_container(LoroMap::new()).unwrap();
            p.insert("nodeName", "paragraph").unwrap();
        }
        viewer_doc.commit();
    }
    let v_delta = viewer_doc.export(ExportMode::updates(&v_prev)).unwrap();
    viewer_ws
        .send_binary(&encode_sync_update(0, &v_delta))
        .await;

    let denial_frame = viewer_ws.recv_binary().await;
    assert_eq!(denial_frame[0], MSG_AUTH_STATUS);
    let denial: AuthStatusPayload = serde_json::from_slice(&denial_frame[2..]).unwrap();
    assert_eq!(denial.error_code.as_deref(), Some("ERR_READ_ONLY"));

    // Edit-role client sending an illegal non-GFM node is closed with 4403 without corrupting room_doc.
    let (mut rogue_ws, _, rogue_doc) = handshake_peer(addr, "name=Rogue&role=edit&color=4").await;
    let r_prev = rogue_doc.oplog_vv();
    {
        let root = rogue_doc.get_map("doc");
        if let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children") {
            let bad = children.push_container(LoroMap::new()).unwrap();
            bad.insert("nodeName", "scriptTagInjection").unwrap();
        }
        rogue_doc.commit();
    }
    let bad_delta = rogue_doc.export(ExportMode::updates(&r_prev)).unwrap();
    rogue_ws
        .send_binary(&encode_sync_update(0, &bad_delta))
        .await;

    match rogue_ws.recv_next().await {
        WsFrame::Close(code, _) => assert_eq!(code, 4403),
        WsFrame::Binary(_) => panic!("expected 4403 close frame on schema violation"),
    }

    // Fresh peer joining after rogue_ws rejection must see uncorrupted canonical room_doc.
    let (mut carol_ws, _, carol_doc) = handshake_peer(addr, "name=Carol&role=view&color=5").await;
    let carol_pm = export_prosemirror_json(&carol_doc, ViewProjection::Full).unwrap();
    assert_eq!(carol_pm, alice_pm);
    assert!(!String::from_utf8_lossy(&carol_pm).contains("scriptTagInjection"));

    alice_ws.send_close().await;
    bob_ws.send_close().await;
    viewer_ws.send_close().await;
    carol_ws.send_close().await;
}

#[tokio::test]
async fn https_public_url_restricts_csp_to_wss_only() {
    let mut cfg = Config::default();
    cfg.app.public_url = "https://paraph.example.com".to_owned();
    let addr = spawn_test_server_with_config(cfg).await;

    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET /d/spike HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).await.unwrap();
    let lower = String::from_utf8_lossy(&raw_resp).to_ascii_lowercase();

    assert!(lower.contains("connect-src 'self' wss:;"), "got: {lower}");
    assert!(!lower.contains("connect-src 'self' ws:"), "got: {lower}");
}

#[tokio::test]
async fn cumulative_max_doc_bytes_closes_with_1009_without_corrupting_doc() {
    let mut cfg = Config::default();
    cfg.server.max_doc_bytes = 16_384;
    cfg.server.max_ws_message_bytes = 1024 * 1024;
    let addr = spawn_test_server_with_config(cfg).await;

    let (mut alice_ws, _, alice_doc) =
        handshake_peer_in_doc(addr, "size-limit-doc", "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, _, bob_doc) =
        handshake_peer_in_doc(addr, "size-limit-doc", "name=Bob&role=edit&color=1").await;

    // Generate incompressible pseudo-random ASCII chunks (~4.5 KiB each) so each individual
    // update stays well below max_doc_bytes and max_ws_message_bytes, while cumulative snapshot
    // size exceeds 16_384 bytes after several updates.
    let mut prng: u64 = 0x1234_5678_9abc_def0;
    let mut got_1009 = false;
    let mut accepted_chunks = 0usize;

    for chunk_idx in 0..12 {
        let mut chunk = String::with_capacity(4500);
        for _ in 0..4500 {
            prng = prng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let ch = b'!' + ((prng >> 33) % 90) as u8;
            chunk.push(ch as char);
        }

        let prev_vv = alice_doc.oplog_vv();
        {
            let root = alice_doc.get_map("doc");
            let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children")
            else {
                panic!("missing doc.children");
            };
            let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
                panic!("missing paragraph");
            };
            let Some(ValueOrContainer::Container(Container::List(p_children))) =
                para.get("children")
            else {
                panic!("missing paragraph.children");
            };
            let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
                panic!("missing text");
            };
            text.insert(text.len_unicode(), &chunk).unwrap();
            alice_doc.commit();
        }
        let delta = alice_doc.export(ExportMode::updates(&prev_vv)).unwrap();
        assert!(
            delta.len() < 16_384,
            "single update ({} B) must stay below max_doc_bytes",
            delta.len()
        );
        alice_ws.send_binary(&encode_sync_update(0, &delta)).await;

        // Wait either for Bob to receive the accepted SYNC_UPDATE OR Alice to receive Close(1009).
        // Ignore MSG_EPHEMERAL frames (such as Alice's disconnect tombstone when kicked with 1009).
        loop {
            tokio::select! {
                frame = bob_ws.recv_binary() => {
                    if frame[0] == MSG_EPHEMERAL {
                        continue;
                    }
                    assert_eq!(frame[0], MSG_SYNC);
                    assert_eq!(frame[1], SYNC_UPDATE);
                    bob_doc.import(&frame[10..]).unwrap();
                    accepted_chunks += 1;
                    break;
                }
                alice_frame = alice_ws.recv_next() => {
                    match alice_frame {
                        WsFrame::Close(code, _) => {
                            assert_eq!(code, 1009, "expected Close(1009) on chunk {chunk_idx}");
                            got_1009 = true;
                            break;
                        }
                        WsFrame::Binary(other) if other[0] == MSG_EPHEMERAL => {
                            continue;
                        }
                        WsFrame::Binary(other) => {
                            panic!("unexpected binary frame to Alice: {:?}", &other[..other.len().min(8)]);
                        }
                    }
                }
            }
        }
        if got_1009 {
            break;
        }
    }

    assert!(
        accepted_chunks >= 1,
        "at least one initial chunk should be accepted before hitting 16 KiB"
    );
    assert!(
        got_1009,
        "cumulative updates exceeding 16 KiB must trigger Close(1009)"
    );

    // Fresh peer Carol must match Bob's last accepted state (rejected update did not mutate room_doc).
    let (mut carol_ws, _, carol_doc) =
        handshake_peer_in_doc(addr, "size-limit-doc", "name=Carol&role=view&color=2").await;
    let bob_pm = export_prosemirror_json(&bob_doc, ViewProjection::Full).unwrap();
    let carol_pm = export_prosemirror_json(&carol_doc, ViewProjection::Full).unwrap();
    assert_eq!(carol_pm, bob_pm);
    let final_snap = carol_doc.export(ExportMode::Snapshot).unwrap();
    assert!(
        final_snap.len() <= 16_384,
        "accepted room snapshot ({} B) must not exceed max_doc_bytes (16384)",
        final_snap.len()
    );

    bob_ws.send_close().await;
    carol_ws.send_close().await;
}

#[tokio::test]
async fn idle_room_evicts_after_timeout_and_respawns_cleanly() {
    let mut cfg = Config::default();
    cfg.auth.dev_open_access = true;
    let store = DbStore::connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    let hub = RoomHub::with_idle_timeout(
        store.clone(),
        cfg.server.max_doc_bytes,
        Duration::from_millis(50),
        cfg.crdt.clone(),
    );
    let app = build_app_with_hub(cfg, store, hub.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    assert_eq!(hub.active_room_count(), 0);

    let (mut alice_ws, _, alice_doc) =
        handshake_peer_in_doc(addr, "idle-doc", "name=Alice&role=edit&color=0").await;
    assert_eq!(hub.active_room_count(), 1);

    let prev_vv = alice_doc.oplog_vv();
    {
        let root = alice_doc.get_map("doc");
        let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children")
        else {
            panic!("missing doc.children");
        };
        let Some(ValueOrContainer::Container(Container::Map(para))) = children.get(0) else {
            panic!("missing paragraph");
        };
        let Some(ValueOrContainer::Container(Container::List(p_children))) = para.get("children")
        else {
            panic!("missing paragraph.children");
        };
        let Some(ValueOrContainer::Container(Container::Text(text))) = p_children.get(0) else {
            panic!("missing text");
        };
        text.insert(0, "Temporary room content").unwrap();
        alice_doc.commit();
    }
    let delta = alice_doc.export(ExportMode::updates(&prev_vv)).unwrap();
    alice_ws.send_binary(&encode_sync_update(0, &delta)).await;

    // Disconnect Alice and wait for the 50ms idle room eviction to unload the room actor.
    alice_ws.send_close().await;
    drop(alice_ws);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while hub.active_room_count() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "idle room was not evicted within 2s"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(hub.active_room_count(), 0);

    // Subsequent join cleanly respawns the room actor and reloads persisted edits from DB.
    let (mut bob_ws, _, bob_doc) =
        handshake_peer_in_doc(addr, "idle-doc", "name=Bob&role=edit&color=1").await;
    assert_eq!(hub.active_room_count(), 1);
    let bob_pm =
        String::from_utf8(export_prosemirror_json(&bob_doc, ViewProjection::Full).unwrap())
            .unwrap();
    assert!(
        bob_pm.contains("Temporary room content"),
        "respawned persistent room must reload compacted edits from DB, got: {bob_pm}"
    );
    bob_ws.send_close().await;
}

#[tokio::test]
async fn crowded_room_relay_keeps_the_last_cursor_and_delivers_edits() {
    let addr = spawn_test_server().await;
    let (mut reader, _, replica) = handshake_peer(addr, "name=Reader").await;
    let mut observers = Vec::new();
    for i in 0..7 {
        observers.push(handshake_peer(addr, &format!("name=Observer{i}")).await);
    }
    let (mut writer, auth, doc) = handshake_peer(addr, "name=Writer").await;
    let presence = EphemeralStore::new(30_000);
    let remote = EphemeralStore::new(30_000);
    for i in 0..50 {
        let entry = HashMap::from([(
            "activeThreadId".to_string(),
            LoroValue::String(i.to_string().into()),
        )]);
        presence.set(&auth.ephemeral_key, LoroValue::Map(entry.into()));
        writer
            .send_binary(&encode_ephemeral(&presence.encode_all()))
            .await;
    }
    let vv = doc.oplog_vv();
    first_text_cid(&doc).0.insert(0, "edit").unwrap();
    let update = doc.export(ExportMode::updates(&vv)).unwrap();
    writer
        .send_binary(&encode_sync_update(auth.snapshot_epoch, &update))
        .await;

    let mut relays = 0;
    let mut latest = false;
    while !latest || replica.oplog_vv() != doc.oplog_vv() {
        let frame = reader.recv_binary().await;
        match (frame[0], frame[1]) {
            (MSG_SYNC, SYNC_UPDATE) => {
                replica.import(&frame[10..]).unwrap();
            }
            (MSG_EPHEMERAL, 0) => {
                relays += 1;
                remote.apply(&frame[2..]).unwrap();
                latest = remote.get(&auth.ephemeral_key).unwrap().to_json_value()["activeThreadId"]
                    == "49";
            }
            _ => {}
        }
    }
    assert!(relays < 50);
}

#[tokio::test]
async fn ephemeral_sanitization_and_disconnect_cleanup() {
    let addr = spawn_test_server().await;

    let (mut alice_ws, alice_auth, _) = handshake_peer(addr, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, _) = handshake_peer(addr, "name=Bob&role=suggest&color=1").await;

    let alice_ephemeral = EphemeralStore::new(30_000);

    // Bob crafts a malicious EphemeralStore frame attempting to:
    // 1. Overwrite Alice's key (`alice_auth.ephemeral_key`)
    // 2. Spoof Bob's own name as "CEO" and role as "owner" and mode as "editing" (illegal for Suggest role)
    // 3. Send an oversized 400-byte anchor alongside a valid 16-byte focus cursor
    let tampered = EphemeralStore::new(30_000);
    let mut fake_alice = HashMap::new();
    fake_alice.insert("mode".to_owned(), LoroValue::String("viewing".into()));
    tampered.set(&alice_auth.ephemeral_key, LoroValue::Map(fake_alice.into()));

    let mut spoof_user = HashMap::new();
    spoof_user.insert("id".to_owned(), LoroValue::String("user:ceo".into()));
    spoof_user.insert("name".to_owned(), LoroValue::String("CEO".into()));
    spoof_user.insert("colorIndex".to_owned(), LoroValue::I64(7));

    let mut cursors = HashMap::new();
    cursors.insert(
        "anchor".to_owned(),
        LoroValue::Binary(vec![0xaa; 400].into()),
    );
    cursors.insert("focus".to_owned(), LoroValue::Binary(vec![0xbb; 16].into()));

    let mut bob_entry = HashMap::new();
    bob_entry.insert("user".to_owned(), LoroValue::Map(spoof_user.into()));
    bob_entry.insert("role".to_owned(), LoroValue::String("owner".into()));
    bob_entry.insert("mode".to_owned(), LoroValue::String("editing".into()));
    bob_entry.insert("cursor".to_owned(), LoroValue::Map(cursors.into()));
    tampered.set(&bob_auth.ephemeral_key, LoroValue::Map(bob_entry.into()));

    bob_ws
        .send_binary(&encode_ephemeral(&tampered.encode_all()))
        .await;

    let eph_frame = alice_ws.recv_binary().await;
    assert_eq!(eph_frame[0], MSG_EPHEMERAL);
    alice_ephemeral.apply(&eph_frame[2..]).unwrap();

    // Alice's key must NOT have been set by Bob.
    assert!(alice_ephemeral.get(&alice_auth.ephemeral_key).is_none());

    // Bob's entry must have server-enforced identity ("Bob", color 1, role "suggest", mode clamped to "suggesting").
    let bob_val = alice_ephemeral
        .get(&bob_auth.ephemeral_key)
        .expect("Bob presence should be present")
        .to_json_value();
    assert_eq!(bob_val["user"]["name"], "Bob");
    assert_eq!(bob_val["user"]["colorIndex"], 1);
    assert_eq!(bob_val["role"], "suggest");
    assert_eq!(bob_val["mode"], "suggesting");
    assert!(bob_val["cursor"]["anchor"].is_null());
    assert!(bob_val["cursor"]["focus"].is_array());

    // Now Bob disconnects immediately (within the same millisecond window on loopback).
    bob_ws.send_close().await;
    drop(bob_ws);

    // Alice must receive the deletion tombstone removing Bob's presence immediately.
    let tombstone_frame = alice_ws.recv_binary().await;
    assert_eq!(tombstone_frame[0], MSG_EPHEMERAL);
    alice_ephemeral.apply(&tombstone_frame[2..]).unwrap();
    assert!(
        alice_ephemeral.get(&bob_auth.ephemeral_key).is_none(),
        "Bob's ephemeral presence must be deleted on disconnect"
    );

    alice_ws.send_close().await;
}

const TEST_PRESENCE_TIMEOUT: Duration = Duration::from_millis(1200);
const TEST_PRESENCE_KEEPALIVE: Duration = Duration::from_millis(300);

async fn spawn_presence_test_server() -> SocketAddr {
    let mut cfg = Config::default();
    cfg.auth.dev_open_access = true;
    let store = DbStore::connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    let hub = RoomHub::new(store.clone(), cfg.server.max_doc_bytes, cfg.crdt.clone())
        .with_presence_timing(TEST_PRESENCE_TIMEOUT, TEST_PRESENCE_KEEPALIVE);
    let app = build_app_with_hub(cfg, store, hub);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

/// A client-side presence store with the same expiry as the server under test.
fn test_presence_store() -> EphemeralStore {
    EphemeralStore::new(TEST_PRESENCE_TIMEOUT.as_millis() as i64)
}

async fn publish_presence(ws: &mut RawWsClient, auth: &AuthStatusPayload) {
    let local = test_presence_store();
    let entry = HashMap::from([("mode".to_owned(), LoroValue::String("editing".into()))]);
    local.set(&auth.ephemeral_key, LoroValue::Map(entry.into()));
    ws.send_binary(&encode_ephemeral(&local.encode(&auth.ephemeral_key)))
        .await;
}

/// Applies presence frames for `duration`, sweeping expired records every half timeout the way
/// the web client does, and returns whether `key` was present after each sweep.
async fn sweep_presence(
    ws: &mut RawWsClient,
    store: &EphemeralStore,
    key: &str,
    duration: Duration,
) -> Vec<bool> {
    let deadline = tokio::time::Instant::now() + duration;
    let mut next_sweep = tokio::time::Instant::now() + TEST_PRESENCE_TIMEOUT / 2;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline {
        if let Some(frame) = ws.try_recv_binary(Duration::from_millis(20)).await {
            if frame[0] == MSG_EPHEMERAL {
                store.apply(&frame[2..]).unwrap();
            }
        }
        if tokio::time::Instant::now() >= next_sweep {
            store.remove_outdated();
            seen.push(store.get(key).is_some());
            next_sweep += TEST_PRESENCE_TIMEOUT / 2;
        }
    }
    seen
}

#[tokio::test]
async fn idle_peer_stays_visible_past_the_presence_timeout() {
    let addr = spawn_presence_test_server().await;
    let (mut alice_ws, _, _) = handshake_peer(addr, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, _) = handshake_peer(addr, "name=Bob&role=edit&color=1").await;

    // Bob publishes once, then stays connected without touching his presence.
    publish_presence(&mut bob_ws, &bob_auth).await;

    let alice_view = test_presence_store();
    let seen = sweep_presence(
        &mut alice_ws,
        &alice_view,
        &bob_auth.ephemeral_key,
        TEST_PRESENCE_TIMEOUT * 4,
    )
    .await;
    assert!(
        seen.iter().all(|&present| present),
        "idle but connected Bob must stay in Alice's presence past the timeout; \
         present after each sweep: {seen:?}"
    );
    bob_ws.send_close().await;
    alice_ws.send_close().await;
}

#[tokio::test]
async fn late_joiner_sees_an_idle_peer() {
    let addr = spawn_presence_test_server().await;
    let (mut alice_ws, alice_auth, _) = handshake_peer(addr, "name=Alice&role=edit&color=0").await;
    publish_presence(&mut alice_ws, &alice_auth).await;

    // Alice idles for longer than a record lives without a refresh.
    tokio::time::sleep(TEST_PRESENCE_TIMEOUT * 2).await;

    let carol_view = test_presence_store();
    let (mut carol_ws, _, _) = handshake_peer_with_presence(
        addr,
        "test-doc",
        "name=Carol&role=edit&color=2",
        Some(&carol_view),
    )
    .await;
    assert!(
        carol_view.get(&alice_auth.ephemeral_key).is_some(),
        "a late joiner must receive the idle peer's presence in its join snapshot"
    );
    carol_ws.send_close().await;
    alice_ws.send_close().await;
}

#[tokio::test]
async fn disconnected_peer_is_removed_promptly_despite_keepalive() {
    let addr = spawn_presence_test_server().await;
    let (mut alice_ws, _, _) = handshake_peer(addr, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, _) = handshake_peer(addr, "name=Bob&role=edit&color=1").await;
    publish_presence(&mut bob_ws, &bob_auth).await;

    let alice_view = test_presence_store();
    // Let a few keepalives pass so the disconnect races a refreshed record.
    let seen = sweep_presence(
        &mut alice_ws,
        &alice_view,
        &bob_auth.ephemeral_key,
        TEST_PRESENCE_KEEPALIVE * 3,
    )
    .await;
    assert!(
        seen.iter().all(|&present| present),
        "Bob visible before leaving"
    );
    assert!(alice_view.get(&bob_auth.ephemeral_key).is_some());

    bob_ws.send_close().await;
    drop(bob_ws);

    // The tombstone must arrive well before the record could expire on its own.
    let deadline = tokio::time::Instant::now() + TEST_PRESENCE_TIMEOUT / 3;
    while alice_view.get(&bob_auth.ephemeral_key).is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "Bob's presence must be removed by the disconnect tombstone, not by expiry"
        );
        if let Some(frame) = alice_ws.try_recv_binary(Duration::from_millis(20)).await {
            if frame[0] == MSG_EPHEMERAL {
                alice_view.apply(&frame[2..]).unwrap();
            }
        }
    }

    // No later keepalive may bring Bob back.
    let seen = sweep_presence(
        &mut alice_ws,
        &alice_view,
        &bob_auth.ephemeral_key,
        TEST_PRESENCE_TIMEOUT * 2,
    )
    .await;
    assert!(
        seen.iter().all(|&present| !present),
        "a departed peer must not be revived by keepalive: {seen:?}"
    );
    alice_ws.send_close().await;
}

fn first_text_cid(doc: &LoroDoc) -> (LoroText, ContainerID) {
    let root = doc.get_map("doc");
    let Some(ValueOrContainer::Container(Container::List(children))) = root.get("children") else {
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
        panic!("missing first LoroText");
    };
    let cid = text.id();
    (text, cid)
}

async fn recv_next_sync_update(client: &mut RawWsClient) -> Vec<u8> {
    loop {
        let frame = client.recv_binary().await;
        if frame[0] == MSG_EPHEMERAL {
            continue;
        }
        assert_eq!(frame[0], MSG_SYNC);
        assert_eq!(frame[1], SYNC_UPDATE);
        return frame[10..].to_vec();
    }
}

async fn expect_close_4403(client: &mut RawWsClient, attack_label: &str) {
    loop {
        match client.recv_next().await {
            WsFrame::Close(code, _) => {
                assert_eq!(
                    code, 4403,
                    "attack '{attack_label}' must close with 4403, got {code}"
                );
                return;
            }
            WsFrame::Binary(frame) if frame[0] == MSG_EPHEMERAL => continue,
            WsFrame::Binary(frame) => {
                panic!(
                    "attack '{attack_label}' expected Close(4403), got binary frame {:?}",
                    &frame[..frame.len().min(8)]
                );
            }
        }
    }
}

fn make_meta_value(
    sug_id: &str,
    author_id: &str,
    author_name: &str,
    parent_id: Option<&str>,
) -> LoroValue {
    let mut m = HashMap::new();
    m.insert("id".to_owned(), LoroValue::String(sug_id.to_owned().into()));
    m.insert(
        "authorId".to_owned(),
        LoroValue::String(author_id.to_owned().into()),
    );
    m.insert(
        "authorName".to_owned(),
        LoroValue::String(author_name.to_owned().into()),
    );
    m.insert("createdAt".to_owned(), LoroValue::I64(1_700_000_000_000));
    m.insert(
        "parentId".to_owned(),
        match parent_id {
            Some(p) => LoroValue::String(p.to_owned().into()),
            None => LoroValue::Null,
        },
    );
    LoroValue::Map(m.into())
}

#[tokio::test]
async fn suggest_role_valid_updates_relay_and_forged_updates_close_with_4403() {
    let addr = spawn_test_server().await;
    let doc_id = "suggest-guard-doc";

    let (mut alice_ws, alice_auth, alice_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, bob_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Bob&role=suggest&color=1").await;

    let alice_actor = VerifiedActor {
        actor_key: alice_auth.actor_key.clone(),
        display_name: alice_auth.display_name.clone(),
        role: Role::Edit,
    };
    let bob_actor = VerifiedActor {
        actor_key: bob_auth.actor_key.clone(),
        display_name: bob_auth.display_name.clone(),
        role: Role::Suggest,
    };

    // Alice writes baseline text + one suggestion by Alice (" (draft)").
    let prev_vv = alice_doc.oplog_vv();
    let (alice_text, cid) = first_text_cid(&alice_doc);
    alice_text
        .insert(0, "We use Postgres 14 for primary nodes.")
        .unwrap();
    alice_doc.commit();
    let base_delta = alice_doc.export(ExportMode::updates(&prev_vv)).unwrap();
    alice_ws
        .send_binary(&encode_sync_update(0, &base_delta))
        .await;
    bob_doc
        .import(&recv_next_sync_update(&mut bob_ws).await)
        .unwrap();

    let alice_sug = build_suggest_text_edit(
        &alice_doc,
        &cid,
        37..37,
        " (draft)",
        &alice_actor,
        "sug_alice_1",
        &SuggestCoalesceContext::fresh(1_000),
    )
    .unwrap();
    alice_ws
        .send_binary(&encode_sync_update(0, &alice_sug.update_bytes))
        .await;
    bob_doc
        .import(&recv_next_sync_update(&mut bob_ws).await)
        .unwrap();

    // Bob performs valid Suggest operations: replace "14" -> "16", bold "Postgres",
    // delete "primary ", nested replace inside Alice's "(draft)", and self-withdraw.
    let rep = build_suggest_text_edit(
        &bob_doc,
        &cid,
        16..18,
        "16",
        &bob_actor,
        "sug_bob_rep",
        &SuggestCoalesceContext::fresh(2_000),
    )
    .unwrap();
    bob_ws
        .send_binary(&encode_sync_update(0, &rep.update_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();

    let fmt = build_suggest_format_edit(
        &bob_doc,
        &cid,
        7..15,
        "bold",
        None,
        FormatOp::Add,
        &bob_actor,
        "sug_bob_fmt",
        3_000,
    )
    .unwrap();
    bob_ws
        .send_binary(&encode_sync_update(0, &fmt.update_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();

    // Valid nested replacement inside Alice's "(draft)".
    let bob_str = first_text_cid(&bob_doc).0.to_string();
    let draft_pos = bob_str.find("draft").unwrap();
    let nested = build_suggest_text_edit(
        &bob_doc,
        &cid,
        draft_pos..(draft_pos + 5),
        "final",
        &bob_actor,
        "sug_bob_nested",
        &SuggestCoalesceContext::fresh(4_000),
    )
    .unwrap();
    assert_eq!(nested.parent_id.as_deref(), Some("sug_alice_1"));
    bob_ws
        .send_binary(&encode_sync_update(0, &nested.update_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();

    // Valid self-withdrawal of sug_bob_fmt.
    let withdraw_bytes = withdraw_own_suggestion(&bob_doc, "sug_bob_fmt", &bob_actor).unwrap();
    bob_ws
        .send_binary(&encode_sync_update(0, &withdraw_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();

    let expected_pm = export_prosemirror_json(&alice_doc, ViewProjection::Full).unwrap();
    assert_eq!(
        expected_pm,
        export_prosemirror_json(&bob_doc, ViewProjection::Full).unwrap()
    );

    // Execute 8 distinct forged attacks over real binary WebSockets as role=suggest.
    type AttackFn = Box<dyn FnOnce(&LoroDoc, &AuthStatusPayload, &str) -> Vec<u8>>;
    let attacks: Vec<(&str, AttackFn)> = vec![
        (
            "raw baseline deletion",
            Box::new(move |doc, _auth, _alice_key| {
                let vv = doc.oplog_vv();
                first_text_cid(doc).0.delete(0, 6).unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "unmarked insertion",
            Box::new(move |doc, _auth, _alice_key| {
                let vv = doc.oplog_vv();
                first_text_cid(doc).0.insert(0, "UNMARKED ").unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "unmarked text inside new block",
            Box::new(move |doc, auth, _alice_key| {
                let vv = doc.oplog_vv();
                let root = doc.get_map("doc");
                let ValueOrContainer::Container(Container::List(children)) =
                    root.get("children").unwrap()
                else {
                    panic!("missing children");
                };
                let p = children.push_container(LoroMap::new()).unwrap();
                p.insert("nodeName", "paragraph").unwrap();
                let attrs = p.insert_container("attributes", LoroMap::new()).unwrap();
                let mut sb = HashMap::new();
                sb.insert("id".to_owned(), LoroValue::String("sug_blk".into()));
                sb.insert(
                    "authorId".to_owned(),
                    LoroValue::String(auth.actor_key.clone().into()),
                );
                sb.insert(
                    "authorName".to_owned(),
                    LoroValue::String(auth.display_name.clone().into()),
                );
                sb.insert("createdAt".to_owned(), LoroValue::I64(5_000));
                sb.insert("op".to_owned(), LoroValue::String("insert".into()));
                attrs
                    .insert("suggestionBlock", LoroValue::Map(sb.into()))
                    .unwrap();
                let pc = p.insert_container("children", LoroList::new()).unwrap();
                let t = pc.push_container(LoroText::new()).unwrap();
                t.insert(0, "stealth unmarked paragraph").unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "spoofed authorId",
            Box::new(move |doc, _auth, alice_key| {
                let vv = doc.oplog_vv();
                let (t, _) = first_text_cid(doc);
                t.insert(0, "Spoof ").unwrap();
                t.mark(
                    0..6,
                    "suggestionInsert:sug_spoof",
                    make_meta_value("sug_spoof", alice_key, "Alice", None),
                )
                .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "retroactive suggestionInsert on baseline",
            Box::new(move |doc, auth, _alice_key| {
                let vv = doc.oplog_vv();
                let (t, _) = first_text_cid(doc);
                t.mark(
                    0..6,
                    "suggestionInsert:sug_wrap",
                    make_meta_value("sug_wrap", &auth.actor_key, &auth.display_name, None),
                )
                .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "unauthorized unmark of Alice suggestion",
            Box::new(move |doc, _auth, _alice_key| {
                let vv = doc.oplog_vv();
                let (t, _) = first_text_cid(doc);
                let s = t.to_string();
                let start = s.find(" (").unwrap();
                t.unmark(start..(start + 3), "suggestionInsert:sug_alice_1")
                    .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "direct bold content mark mutation",
            Box::new(move |doc, _auth, _alice_key| {
                let vv = doc.oplog_vv();
                let (t, _) = first_text_cid(doc);
                t.mark(0..6, "bold", LoroValue::Map(Default::default()))
                    .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
        (
            "missing nested parentId",
            Box::new(move |doc, auth, _alice_key| {
                let vv = doc.oplog_vv();
                let (t, _) = first_text_cid(doc);
                let s = t.to_string();
                let start = s.find(" (").unwrap();
                t.mark(
                    start..(start + 2),
                    "suggestionDelete:sug_noparent",
                    make_meta_value("sug_noparent", &auth.actor_key, &auth.display_name, None),
                )
                .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        ),
    ];

    for (label, build_attack) in attacks {
        let (mut rogue_ws, rogue_auth, rogue_doc) =
            handshake_peer_in_doc(addr, doc_id, "name=Rogue&role=suggest&color=4").await;
        let forged_bytes = build_attack(&rogue_doc, &rogue_auth, &alice_auth.actor_key);
        rogue_ws
            .send_binary(&encode_sync_update(0, &forged_bytes))
            .await;
        expect_close_4403(&mut rogue_ws, label).await;
    }

    // Confirm Alice received zero SYNC_UPDATE broadcasts from any of the 8 forged attacks.
    let unexpected = tokio::time::timeout(Duration::from_millis(120), async {
        loop {
            let f = alice_ws.recv_binary().await;
            if f[0] == MSG_SYNC {
                return f;
            }
        }
    })
    .await;
    assert!(
        unexpected.is_err(),
        "honest peer Alice must not receive any MSG_SYNC broadcast from rejected forged updates"
    );

    // Fresh peer Carol must observe the exact untouched document state from before all 8 attacks.
    let (mut carol_ws, _, carol_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Carol&role=view&color=5").await;
    let carol_pm = export_prosemirror_json(&carol_doc, ViewProjection::Full).unwrap();
    assert_eq!(carol_pm, expected_pm);

    // Honest Suggest edit after shadow resets must still validate and relay cleanly.
    let after = build_suggest_text_edit(
        &bob_doc,
        &cid,
        0..0,
        "Note: ",
        &bob_actor,
        "sug_bob_after",
        &SuggestCoalesceContext::fresh(10_000),
    )
    .unwrap();
    bob_ws
        .send_binary(&encode_sync_update(0, &after.update_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();
    assert!(first_text_cid(&alice_doc)
        .0
        .to_string()
        .starts_with("Note: We use Postgres"));

    alice_ws.send_close().await;
    bob_ws.send_close().await;
    carol_ws.send_close().await;
}

#[tokio::test]
async fn suggest_role_block_bypasses_and_sync_step2_forged_ops_close_with_4403() {
    let addr = spawn_test_server().await;
    let doc_id = "suggest-bypasses-doc";

    let (mut alice_ws, _alice_auth, alice_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, bob_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Bob&role=suggest&color=1").await;
    let (mut carol_ws, carol_auth, carol_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Carol&role=suggest&color=2").await;

    let bob_actor = VerifiedActor {
        actor_key: bob_auth.actor_key.clone(),
        display_name: bob_auth.display_name.clone(),
        role: Role::Suggest,
    };
    let carol_actor = VerifiedActor {
        actor_key: carol_auth.actor_key.clone(),
        display_name: carol_auth.display_name.clone(),
        role: Role::Suggest,
    };

    // Alice writes baseline text.
    let prev_vv = alice_doc.oplog_vv();
    first_text_cid(&alice_doc)
        .0
        .insert(0, "Baseline document.")
        .unwrap();
    alice_doc.commit();
    let base_delta = alice_doc.export(ExportMode::updates(&prev_vv)).unwrap();
    alice_ws
        .send_binary(&encode_sync_update(0, &base_delta))
        .await;
    let b_u = recv_next_sync_update(&mut bob_ws).await;
    bob_doc.import(&b_u).unwrap();
    let c_u = recv_next_sync_update(&mut carol_ws).await;
    carol_doc.import(&c_u).unwrap();

    // Bob validly inserts a paragraph with suggestionBlock(op="insert") + marked text.
    let vv = bob_doc.oplog_vv();
    let bob_para_id;
    let bob_attrs_id;
    let bob_text_id;
    {
        let root = bob_doc.get_map("doc");
        let ValueOrContainer::Container(Container::List(children)) = root.get("children").unwrap()
        else {
            panic!("missing doc.children");
        };
        let p = children.push_container(LoroMap::new()).unwrap();
        p.insert("nodeName", "paragraph").unwrap();
        let attrs = p.insert_container("attributes", LoroMap::new()).unwrap();
        let mut sb = HashMap::new();
        sb.insert("id".to_owned(), LoroValue::String("sug_bob_blk".into()));
        sb.insert(
            "authorId".to_owned(),
            LoroValue::String(bob_actor.actor_key.clone().into()),
        );
        sb.insert(
            "authorName".to_owned(),
            LoroValue::String(bob_actor.display_name.clone().into()),
        );
        sb.insert("createdAt".to_owned(), LoroValue::I64(2_000));
        sb.insert("op".to_owned(), LoroValue::String("insert".into()));
        attrs
            .insert("suggestionBlock", LoroValue::Map(sb.into()))
            .unwrap();
        let pc = p.insert_container("children", LoroList::new()).unwrap();
        let t = pc.push_container(LoroText::new()).unwrap();
        t.insert(0, "Bob block text").unwrap();
        t.mark(
            0..14,
            "suggestionInsert:sug_bob_blk",
            make_meta_value(
                "sug_bob_blk",
                &bob_actor.actor_key,
                &bob_actor.display_name,
                None,
            ),
        )
        .unwrap();
        bob_para_id = p.id();
        bob_attrs_id = attrs.id();
        bob_text_id = t.id();
        bob_doc.commit();
    }
    let bob_blk_delta = bob_doc.export(ExportMode::updates(&vv)).unwrap();
    bob_ws
        .send_binary(&encode_sync_update(0, &bob_blk_delta))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();
    carol_doc
        .import(&recv_next_sync_update(&mut carol_ws).await)
        .unwrap();

    // Carol adds a nested edit inside Bob's inserted block.
    let carol_nested = build_suggest_text_edit(
        &carol_doc,
        &bob_text_id,
        4..9,
        "section",
        &carol_actor,
        "sug_carol_nested",
        &SuggestCoalesceContext::fresh(3_000),
    )
    .unwrap();
    carol_ws
        .send_binary(&encode_sync_update(0, &carol_nested.update_bytes))
        .await;
    alice_doc
        .import(&recv_next_sync_update(&mut alice_ws).await)
        .unwrap();
    bob_doc
        .import(&recv_next_sync_update(&mut bob_ws).await)
        .unwrap();

    let expected_pm = export_prosemirror_json(&alice_doc, ViewProjection::Full).unwrap();

    // Helper: Bob reconnects with the SAME actor_key (`name=Bob&role=suggest&color=1`) to try
    // each Blocker #1 bypass against his own inserted block over real binary WebSocket frames.
    type BobAttackFn = Box<dyn FnOnce(&LoroDoc, &AuthStatusPayload) -> Vec<u8>>;
    let run_bob_attack = |label: &'static str, use_sync_step2: bool, build: BobAttackFn| async move {
        let (mut ws, auth, doc) =
            handshake_peer_in_doc(addr, doc_id, "name=Bob&role=suggest&color=1").await;
        let bytes = build(&doc, &auth);
        let frame = if use_sync_step2 {
            encode_sync_step2(0, &bytes)
        } else {
            encode_sync_update(0, &bytes)
        };
        ws.send_binary(&frame).await;
        expect_close_4403(&mut ws, label).await;
    };

    // Bypass A1: delete("attributes") on own inserted NodeMap.
    {
        let para_id = bob_para_id.clone();
        run_bob_attack(
            "Bypass A1: delete(attributes) on own block",
            false,
            Box::new(move |doc, _| {
                let vv = doc.oplog_vv();
                doc.get_map(para_id).delete("attributes").unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        )
        .await;
    }

    // Bypass A2: replace("attributes") with empty LoroMap on own inserted NodeMap.
    {
        let para_id = bob_para_id.clone();
        run_bob_attack(
            "Bypass A2: insert_container(attributes, empty) on own block",
            false,
            Box::new(move |doc, _| {
                let vv = doc.oplog_vv();
                doc.get_map(para_id)
                    .insert_container("attributes", LoroMap::new())
                    .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        )
        .await;
    }

    // Bypass A3: delete("children") on own inserted block carrying Carol's nested edit.
    {
        let para_id = bob_para_id.clone();
        run_bob_attack(
            "Bypass A3: delete(children) with nested author edit",
            false,
            Box::new(move |doc, _| {
                let vv = doc.oplog_vv();
                doc.get_map(para_id).delete("children").unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        )
        .await;
    }

    // Bypass B: downgrade suggestionBlock.op from "insert" -> "attr".
    {
        let attrs_id = bob_attrs_id.clone();
        run_bob_attack(
            "Bypass B: downgrade suggestionBlock.op insert -> attr",
            false,
            Box::new(move |doc, auth| {
                let vv = doc.oplog_vv();
                let mut sb = HashMap::new();
                sb.insert("id".to_owned(), LoroValue::String("sug_bob_blk".into()));
                sb.insert(
                    "authorId".to_owned(),
                    LoroValue::String(auth.actor_key.clone().into()),
                );
                sb.insert(
                    "authorName".to_owned(),
                    LoroValue::String(auth.display_name.clone().into()),
                );
                sb.insert("createdAt".to_owned(), LoroValue::I64(4_000));
                sb.insert("op".to_owned(), LoroValue::String("attr".into()));
                doc.get_map(attrs_id)
                    .insert("suggestionBlock", LoroValue::Map(sb.into()))
                    .unwrap();
                doc.commit();
                doc.export(ExportMode::updates(&vv)).unwrap()
            }),
        )
        .await;
    }

    // Bypass C: insert horizontalRule with op == "split".
    run_bob_attack(
        "Bypass C: horizontalRule with op == split",
        false,
        Box::new(move |doc, auth| {
            let vv = doc.oplog_vv();
            let root = doc.get_map("doc");
            let ValueOrContainer::Container(Container::List(children)) =
                root.get("children").unwrap()
            else {
                panic!("missing children");
            };
            let hr = children.push_container(LoroMap::new()).unwrap();
            hr.insert("nodeName", "horizontalRule").unwrap();
            let attrs = hr.insert_container("attributes", LoroMap::new()).unwrap();
            let mut sb = HashMap::new();
            sb.insert("id".to_owned(), LoroValue::String("sug_hr".into()));
            sb.insert(
                "authorId".to_owned(),
                LoroValue::String(auth.actor_key.clone().into()),
            );
            sb.insert(
                "authorName".to_owned(),
                LoroValue::String(auth.display_name.clone().into()),
            );
            sb.insert("createdAt".to_owned(), LoroValue::I64(4_500));
            sb.insert("op".to_owned(), LoroValue::String("split".into()));
            attrs
                .insert("suggestionBlock", LoroValue::Map(sb.into()))
                .unwrap();
            doc.commit();
            doc.export(ExportMode::updates(&vv)).unwrap()
        }),
    )
    .await;

    // Minor 4a: Forged Suggest ops sent inside SYNC_STEP_2 (reconnecting offline Suggest peer).
    run_bob_attack(
        "forged Suggest op inside SYNC_STEP_2",
        true,
        Box::new(move |doc, _| {
            let vv = doc.oplog_vv();
            first_text_cid(doc).0.delete(0, 8).unwrap();
            doc.commit();
            doc.export(ExportMode::updates(&vv)).unwrap()
        }),
    )
    .await;

    // Confirm room_doc remained completely untouched across all bypasses + SYNC_STEP_2 attack.
    let (mut observer_ws, _, observer_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Observer&role=view&color=5").await;
    assert_eq!(
        export_prosemirror_json(&observer_doc, ViewProjection::Full).unwrap(),
        expected_pm
    );

    alice_ws.send_close().await;
    bob_ws.send_close().await;
    carol_ws.send_close().await;
    observer_ws.send_close().await;
}

#[tokio::test]
async fn suggest_role_exceeding_max_doc_bytes_closes_with_1009_without_corrupting_doc() {
    let mut cfg = Config::default();
    cfg.server.max_doc_bytes = 16_384;
    cfg.server.max_ws_message_bytes = 1024 * 1024;
    let addr = spawn_test_server_with_config(cfg).await;
    let doc_id = "suggest-size-limit-doc";

    let (mut alice_ws, _, alice_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Alice&role=edit&color=0").await;
    let (mut bob_ws, bob_auth, bob_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Bob&role=suggest&color=1").await;

    let bob_actor = VerifiedActor {
        actor_key: bob_auth.actor_key.clone(),
        display_name: bob_auth.display_name.clone(),
        role: Role::Suggest,
    };
    let (_, cid) = first_text_cid(&bob_doc);

    let mut prng: u64 = 0xfeed_face_cafe_beef;
    let mut got_1009 = false;
    let mut accepted_chunks = 0usize;

    for chunk_idx in 0..12 {
        let mut chunk = String::with_capacity(4200);
        for _ in 0..4200 {
            prng = prng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let ch = b'!' + ((prng >> 33) % 90) as u8;
            chunk.push(ch as char);
        }
        let end_len = first_text_cid(&bob_doc).0.len_unicode();
        let res = build_suggest_text_edit(
            &bob_doc,
            &cid,
            end_len..end_len,
            &chunk,
            &bob_actor,
            &format!("sug_big_{chunk_idx}"),
            &SuggestCoalesceContext::fresh(1_000 + (chunk_idx as i64) * 10_000),
        )
        .unwrap();
        assert!(
            res.update_bytes.len() < 16_384,
            "single Suggest update ({} B) must stay below max_doc_bytes",
            res.update_bytes.len()
        );
        bob_ws
            .send_binary(&encode_sync_update(0, &res.update_bytes))
            .await;

        loop {
            tokio::select! {
                frame = alice_ws.recv_binary() => {
                    if frame[0] == MSG_EPHEMERAL {
                        continue;
                    }
                    assert_eq!(frame[0], MSG_SYNC);
                    assert_eq!(frame[1], SYNC_UPDATE);
                    alice_doc.import(&frame[10..]).unwrap();
                    accepted_chunks += 1;
                    break;
                }
                bob_frame = bob_ws.recv_next() => {
                    match bob_frame {
                        WsFrame::Close(code, _) => {
                            assert_eq!(code, 1009, "expected Close(1009) on Suggest chunk {chunk_idx}");
                            got_1009 = true;
                            break;
                        }
                        WsFrame::Binary(other) if other[0] == MSG_EPHEMERAL => continue,
                        WsFrame::Binary(other) => {
                            panic!("unexpected binary frame to Bob: {:?}", &other[..other.len().min(8)]);
                        }
                    }
                }
            }
        }
        if got_1009 {
            break;
        }
    }

    assert!(accepted_chunks >= 1, "initial Suggest chunk should succeed");
    assert!(
        got_1009,
        "cumulative Suggest updates exceeding max_doc_bytes must trigger Close(1009)"
    );

    let (mut carol_ws, _, carol_doc) =
        handshake_peer_in_doc(addr, doc_id, "name=Carol&role=view&color=2").await;
    assert_eq!(
        export_prosemirror_json(&carol_doc, ViewProjection::Full).unwrap(),
        export_prosemirror_json(&alice_doc, ViewProjection::Full).unwrap()
    );
    let final_snap = carol_doc.export(ExportMode::Snapshot).unwrap();
    assert!(
        final_snap.len() <= 16_384,
        "accepted room snapshot ({} B) must stay <= 16384",
        final_snap.len()
    );

    alice_ws.send_close().await;
    carol_ws.send_close().await;
}

#[tokio::test]
async fn shutdown_closes_editors_and_compacts_every_acknowledged_edit() {
    use axum::{
        body::{to_bytes, Body},
        handler::Handler,
        routing::{any_service, get},
    };
    use tokio::sync::{oneshot, Notify};
    let mut cfg = Config::default();
    cfg.auth.dev_open_access = true;
    cfg.metrics.enabled = true;
    cfg.crdt.wal_flush_ms = 60_000;
    let store = DbStore::connect("sqlite::memory:").await.unwrap();
    let (app, hub) = build_app(cfg, store.clone());
    let scraper = any_service(app.clone());
    // An in-flight HTTP handler holds the drain open until the clients see Close.
    let started = std::sync::Arc::new(Notify::new());
    let release = std::sync::Arc::new(Notify::new());
    let app = app.route(
        "/hold",
        get({
            let started = started.clone();
            let release = release.clone();
            move || async move {
                started.notify_one();
                release.notified().await;
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(paraph_server::api::serve_until_shutdown(
        listener,
        app,
        hub,
        async { stopped.await.unwrap() },
    ));
    let mut pending = TcpStream::connect(addr).await.unwrap();
    pending
        .write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    started.notified().await;
    let (mut writer, _, doc) =
        handshake_peer_in_doc(addr, "shutdown-doc", "name=Alice&role=edit").await;
    let (mut observer, _, replica) =
        handshake_peer_in_doc(addr, "shutdown-doc", "name=Bob&role=view").await;
    for edit in ["first", "second", "third"] {
        let since = doc.oplog_vv();
        first_text_cid(&doc).0.insert(0, edit).unwrap();
        doc.commit();
        writer
            .send_binary(&encode_sync_update(
                0,
                &doc.export(ExportMode::updates(&since)).unwrap(),
            ))
            .await;
        replica
            .import(&recv_next_sync_update(&mut observer).await)
            .unwrap();
    }
    let id = store
        .get_doc_by_slug("shutdown-doc")
        .await
        .unwrap()
        .unwrap()
        .id;
    let since = replica.oplog_vv();
    first_text_cid(&replica)
        .0
        .insert(0, "read-only edit")
        .unwrap();
    replica.commit();
    observer
        .send_binary(&encode_sync_update(
            0,
            &replica.export(ExportMode::updates(&since)).unwrap(),
        ))
        .await;
    let denial = observer.recv_binary().await;
    assert_eq!(denial[0], MSG_AUTH_STATUS);
    assert_eq!(
        serde_json::from_slice::<AuthStatusPayload>(&denial[2..])
            .unwrap()
            .error_code
            .as_deref(),
        Some("ERR_READ_ONLY")
    );
    let before = store.load_room_state(id).await.unwrap();
    assert!(before.tail_updates.is_empty());
    let scrape = || async {
        let req = axum::http::Request::get("/metrics")
            .body(Body::empty())
            .unwrap();
        let res = scraper.clone().call(req, ()).await;
        String::from_utf8(to_bytes(res.into_body(), 100_000).await.unwrap().to_vec()).unwrap()
    };
    let active = scrape().await;
    for sample in [
        "paraph_active_rooms 1",
        "paraph_active_ws_connections 2",
        "paraph_ws_connections_total 2",
        "paraph_ws_auth_violations_total 1",
        "paraph_wal_flushes_total 0",
    ] {
        assert!(active.lines().any(|l| l == sample), "{sample}");
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        stop.send(()).unwrap();
        for ws in [&mut writer, &mut observer] {
            loop {
                if let WsFrame::Close(code, reason) = ws.recv_next().await {
                    assert_eq!(reason, "server shutting down");
                    assert_eq!(code, 1001);
                    break;
                }
            }
        }
        release.notify_one();
        server.await.unwrap().unwrap();
    })
    .await
    .expect("shutdown stalled");
    let after = store.load_room_state(id).await.unwrap();
    assert!(after.tail_updates.is_empty());
    let persisted = LoroDoc::from_snapshot(&after.snapshot_blob).unwrap();
    assert_eq!(persisted.oplog_vv(), doc.oplog_vv());
    assert_eq!(
        first_text_cid(&persisted).0.to_string(),
        first_text_cid(&doc).0.to_string()
    );
    let final_metrics = scrape().await;
    for sample in [
        "paraph_active_rooms 0",
        "paraph_active_ws_connections 0",
        "paraph_wal_flushes_total 1",
        "paraph_wal_flush_duration_seconds_count 1",
        "paraph_compactions_total{kind=\"rolling\"} 1",
    ] {
        assert!(final_metrics.lines().any(|l| l == sample), "{sample}");
    }
}
