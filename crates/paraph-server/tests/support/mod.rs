use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use loro::LoroDoc;
use paraph_core::configure_loro_styles;
use paraph_server::rooms::protocol::{
    encode_sync_step1, AuthStatusPayload, MSG_AUTH_STATUS, MSG_EPHEMERAL, MSG_SYNC, SYNC_COMMITTED,
    SYNC_STEP_1, SYNC_STEP_2,
};
use serde_json::Value as JsonValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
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

pub struct EphemeralPostgres {
    dir: TempDir,
    data_dir: PathBuf,
    url: String,
}

impl EphemeralPostgres {
    pub fn start() -> Self {
        let dir = TempDir::new("paraph-auth-pg");
        let data_dir = dir.path.join("data");
        let log_file = dir.path.join("postgres.log");

        let init = Command::new("initdb")
            .arg("-D")
            .arg(&data_dir)
            .arg("-U")
            .arg("postgres")
            .arg("--auth=trust")
            .arg("--no-locale")
            .arg("--encoding=UTF8")
            .output()
            .expect("invoke initdb");
        assert!(
            init.status.success(),
            "initdb failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&init.stdout),
            String::from_utf8_lossy(&init.stderr)
        );

        // Another test can take the free port before PostgreSQL binds it.
        let mut attempts = 0;
        let port = loop {
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|listener| listener.local_addr())
                .expect("find a free pg port")
                .port();
            let start = Command::new("pg_ctl")
                .arg("-D")
                .arg(&data_dir)
                .arg("-l")
                .arg(&log_file)
                .arg("-w")
                .arg("-o")
                .arg(format!(
                    "-h 127.0.0.1 -p {port} -k {} -F",
                    dir.path.display()
                ))
                .arg("start")
                .output()
                .expect("invoke pg_ctl start");
            if start.status.success() {
                break port;
            }
            attempts += 1;
            assert!(
                attempts < 5,
                "pg_ctl start failed: {}",
                std::fs::read_to_string(&log_file).unwrap_or_default()
            );
        };

        let createdb = Command::new("createdb")
            .arg("-h")
            .arg("127.0.0.1")
            .arg("-p")
            .arg(port.to_string())
            .arg("-U")
            .arg("postgres")
            .arg("paraph_auth_test")
            .output()
            .expect("invoke createdb");
        assert!(
            createdb.status.success(),
            "createdb failed: {}",
            String::from_utf8_lossy(&createdb.stderr)
        );

        let url = format!("postgres://postgres@127.0.0.1:{port}/paraph_auth_test");
        Self { dir, data_dir, url }
    }

    pub fn url(&self) -> &str {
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
        let _ = &self.dir;
    }
}

pub struct EphemeralSqlite {
    _dir: TempDir,
    url: String,
}

impl EphemeralSqlite {
    pub fn create() -> Self {
        let dir = TempDir::new("paraph-auth-sq");
        let db_path = dir.path.join("paraph.db");
        let url = format!("sqlite://{}", db_path.display());
        Self { _dir: dir, url }
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

// ---- Raw HTTP + Cookie Jar + Raw WebSocket Helpers ----

#[derive(Default, Clone)]
pub struct CookieJar {
    pub cookies: HashMap<String, String>,
}

impl CookieJar {
    pub fn absorb_set_cookies(&mut self, set_cookies: &[String]) {
        for raw in set_cookies {
            let mut parts = raw.split(';');
            let Some(kv) = parts.next() else {
                continue;
            };
            let Some((name, val)) = kv.split_once('=') else {
                continue;
            };
            let name = name.trim().to_owned();
            let val = val.trim().to_owned();
            let max_age_zero = parts.any(|p| p.trim().eq_ignore_ascii_case("Max-Age=0"));
            if max_age_zero || val.is_empty() {
                self.cookies.remove(&name);
            } else {
                self.cookies.insert(name, val);
            }
        }
    }

    pub fn header_value(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        let joined = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        Some(joined)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }
}

pub struct HttpResp {
    pub status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl AsRef<[u8]> for HttpResp {
    fn as_ref(&self) -> &[u8] {
        &self.body
    }
}

impl HttpResp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set_cookies(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.clone())
            .collect()
    }

    pub fn json(&self) -> JsonValue {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "invalid json ({}): {e}; body={}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: Option<&mut CookieJar>,
    json_body: Option<&JsonValue>,
) -> HttpResp {
    http_req_with_headers(addr, method, path, jar, json_body, &[]).await
}

pub async fn http_req_with_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: Option<&mut CookieJar>,
    json_body: Option<&JsonValue>,
    extra_headers: &[(&str, &str)],
) -> HttpResp {
    let body_bytes = json_body
        .map(|v| serde_json::to_vec(v).expect("encode json"))
        .unwrap_or_default();
    let mut headers = extra_headers.to_vec();
    if json_body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    http_req_bytes(addr, method, path, jar, &body_bytes, &headers).await
}

pub async fn http_req_bytes(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: Option<&mut CookieJar>,
    body_bytes: &[u8],
    extra_headers: &[(&str, &str)],
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.expect("connect http");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(ref jar_ref) = jar {
        if let Some(cookie_hdr) = jar_ref.header_value() {
            req.push_str(&format!("Cookie: {cookie_hdr}\r\n"));
        }
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.unwrap();
    }

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("missing http header terminator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("parse status");

    let mut headers = Vec::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((key, val));
        }
    }

    let body_raw = &raw[split + 4..];
    let body = if is_chunked {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };

    let resp = HttpResp {
        status,
        headers,
        body,
    };
    if let Some(jar_mut) = jar {
        jar_mut.absorb_set_cookies(&resp.set_cookies());
    }
    resp
}

fn decode_chunked(mut src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = src.windows(2).position(|w| w == b"\r\n") {
        let len_str = std::str::from_utf8(&src[..pos]).unwrap_or("0").trim();
        let len = usize::from_str_radix(len_str.split(';').next().unwrap_or("0"), 16).unwrap_or(0);
        src = &src[pos + 2..];
        if len == 0 {
            break;
        }
        let take = len.min(src.len());
        out.extend_from_slice(&src[..take]);
        src = &src[take..];
        if src.starts_with(b"\r\n") {
            src = &src[2..];
        }
    }
    out
}

pub enum WsFrame {
    Binary(Vec<u8>),
    Close(u16),
}

pub struct RawWsClient {
    stream: TcpStream,
    mask_seed: u32,
}

impl RawWsClient {
    pub async fn connect(
        addr: SocketAddr,
        path: &str,
        jar: Option<&CookieJar>,
    ) -> Result<Self, u16> {
        Self::connect_with_origin(addr, path, jar, None).await
    }

    pub async fn connect_with_origin(
        addr: SocketAddr,
        path: &str,
        jar: Option<&CookieJar>,
        origin: Option<&str>,
    ) -> Result<Self, u16> {
        Self::connect_authenticated(addr, path, jar, origin, None).await
    }

    pub async fn connect_authenticated(
        addr: SocketAddr,
        path: &str,
        jar: Option<&CookieJar>,
        origin: Option<&str>,
        token: Option<&str>,
    ) -> Result<Self, u16> {
        let bearer = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let mut stream = TcpStream::connect(addr).await.expect("connect ws");
        let cookie_line = jar
            .and_then(|j| j.header_value())
            .map(|c| format!("Cookie: {c}\r\n"))
            .unwrap_or_default();
        let origin_line = origin
            .map(|o| format!("Origin: {o}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "GET {path}?schema=2 HTTP/1.1\r\n\
             Host: {addr}\r\n\
             {bearer}{origin_line}\
             {cookie_line}\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut header_buf = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        while !header_buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.unwrap();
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
            mask_seed: 0xfeed_face,
        })
    }

    pub async fn send_binary(&mut self, payload: &[u8]) {
        self.send_frame(0x82, payload).await;
    }

    pub async fn send_close(&mut self) {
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
        self.stream.write_all(&frame).await.unwrap();
    }

    pub async fn recv_next(&mut self) -> WsFrame {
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

    pub async fn recv_binary(&mut self) -> Vec<u8> {
        match self.recv_next().await {
            WsFrame::Binary(bytes) => bytes,
            WsFrame::Close(code) => panic!("expected binary frame, got Close({code})"),
        }
    }
}

pub async fn handshake_ws_auth(
    addr: SocketAddr,
    doc_id_or_slug: &str,
    jar: &CookieJar,
) -> (RawWsClient, AuthStatusPayload, LoroDoc) {
    let mut ws = RawWsClient::connect(
        addr,
        &format!("/api/v1/docs/{doc_id_or_slug}/ws"),
        Some(jar),
    )
    .await
    .expect("ws connect must succeed");

    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    let step1 = encode_sync_step1(0, 0, false, &doc.oplog_vv().encode());
    ws.send_binary(&step1).await;

    let mut auth = None;
    let mut synced = false;
    while auth.is_none() || !synced {
        let frame = ws.recv_binary().await;
        match (frame[0], frame[1]) {
            (MSG_AUTH_STATUS, 0x00) => {
                auth = Some(serde_json::from_slice::<AuthStatusPayload>(&frame[2..]).unwrap());
            }
            // A save of an earlier edit can finish while this peer joins.
            (MSG_SYNC, SYNC_STEP_1 | SYNC_COMMITTED) | (MSG_EPHEMERAL, 0x00) => {}
            (MSG_SYNC, SYNC_STEP_2) => {
                doc.import(&frame[10..]).unwrap();
                synced = true;
            }
            other => panic!("unexpected handshake frame: {other:?}"),
        }
    }
    (ws, auth.unwrap(), doc)
}
