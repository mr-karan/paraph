use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use loro::{Container, ExportMode, LoroDoc, ValueOrContainer};
use openidconnect::core::{
    CoreGenderClaim, CoreJsonWebKeySet, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm,
    CoreRsaPrivateSigningKey,
};
use openidconnect::{AccessToken, IdToken, IdTokenClaims, JsonWebKeyId, PrivateSigningKey};
use paraph_core::{configure_loro_styles, Role};
use paraph_server::auth::bootstrap_local_admin;
use paraph_server::auth::oidc::GroupAdditionalClaims;
use paraph_server::auth::tokens::{generate_cap_grant_token, generate_session_token, sha256_bytes};
use paraph_server::config::OidcConfig;
use paraph_server::error::ServerError;
use paraph_server::rooms::protocol::{
    encode_sync_step1, encode_sync_update, AuthStatusPayload, MSG_AUTH_STATUS, MSG_EPHEMERAL,
    MSG_SYNC, SYNC_STEP_1, SYNC_STEP_2,
};
use paraph_server::rooms::{PeerIdentity, RoomHub};
use paraph_server::store::CreateShareLinkInput;
use paraph_server::{build_app, Config, DbStore};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use time::{Duration as TimeDuration, OffsetDateTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

// Throwaway RSA-2048 PKCS#1 private key used strictly by the in-process localhost OIDC mock.
const TEST_OIDC_RSA_PKCS1_PEM: &str = "\
-----BEGIN RSA PRIVATE KEY-----\n\
MIIEpAIBAAKCAQEAx2Zal5iqFw3HfDk+PQHOEgb0kRxn5b5gxKtZ+0y1iwvQZ+Pt\n\
pzABLJdqEaZc6udKKmaiqGomVDVAU++X5Mv3L5GxEBRb+ezqoqeFTzs6wrU1rdPF\n\
OX23qVJBVo9++a5rxvC/sjp+EAZd0uZ/wuBYSSTUt1LGSbSV4AOcQRrarAX2WuVD\n\
sH02eLjDcRrTcG+jnDyckYgE7X5M32/7AbgaEZU578e9/fY4jdBD+WoBxd1ER6/j\n\
NRu7FVKOkyBKCLByrFK7Bn8NGRwCoYn3Ev++PB8lf2n4UfrhGrGQg7LQDcibXl7Q\n\
eZUk046qAZKXUpmU4CjGV8/xdU4U7+8B8mlDlwIDAQABAoIBAFffngXX1AFz45k1\n\
mt2E2Z0tLoNyqsDfDMMvJmjuTcUYsD/QfS+kIqhVk/tyPtmQkykrcPxaR0jt7Mrw\n\
uBYu4uC2SnslFcGG7IJA5CleF0+uTxkrTeu/oPxAESZF97Wt7bZO65PuXhbOz3M9\n\
fElT1+RoFEwz8MmTiUcfIDG61WpgMPYuKvulpUENtx/MU4Q5LbFrTp8kWQDC/kxh\n\
T/ntP2ipohevXrqPvAH7ZiJLtZKTD2k2yKn+aM6dDaVJyT3ugpi2c4qNpxjffuxT\n\
xyjoQdPTsOGmFvxmSAowvygzjUNe/pMkZmX5zg3XqOAiVloZEk5SDXfbFh1bqqIO\n\
uf/FipECgYEA6+PmqDL/YQF0nEyTThMegPaUy6UXeGHgTJrKykCXBDvkZAHaFixJ\n\
DBAEHZlr+WygGcBa5j+kN8z85dV4P57PXxd0PathsiL2i4g2m6P+bFOgybxzSK9b\n\
ZNFbYTbT4ir3CiubbECOxcZuer/IqysqBbGMIswLV9E3khrkzyGUCicCgYEA2GYU\n\
ziqNQNlgImVgno4VeCjoBU4A+p+/NpPq8OW+XtwoEuDoYeE6dBCQr5/1mG6Bpwb4\n\
FCuzCz1l3UPFVLL/ui8CoAo57k8KZsKUBMwRJgygcT6S9m9bV1H58MQ/J7AEkw3W\n\
PE9lNHNVFhcMzxKNpxxifDxdkm0jgommZV7YERECgYEAxQZGushVu91uW7ot8zFO\n\
8iKC55FOCDOgF/vWU5YdTOEFg250jL6SiKu79EkYAW30T231voj7jcv+k614UZNA\n\
28kIQxYpdJN1X9f23IreT/aNvtJTbCtjZ9Lhw1H7KdX/HxSLLaDCX3i9AHO9lRJp\n\
d/Xy+YF6G/BYvQUPhd4i+1MCgYA7nqRMyNxx6XHbCCM+i9bObDbAf2U1p51+4/Hu\n\
vN1eNTm1OdHMZck9APNb764yeP+vjPP8Wq3RgvD1rR5I36glG56ViTu8tHohJaqy\n\
R6bR3Ni3Wo4S50s7G5LJCsh7nrsj6MQFibpQYRYoJ+GXi30LdX6My/TbysXlyRbX\n\
BvJwgQKBgQDgTceotBMsoKnLG1Do7PhrT5C6qR3Qg32pMOQzFkn5Rv9InK/BV5C8\n\
wV4gTHCukarL/xZ0piCA/NgzM34vtkJoqOAdm4ma4aJcZAPv7Br803WKQULLSD0M\n\
tS3xlwxGozVbKHiXkcCK31UNkjCzDJedVvo2Fyd98zxAFPzwGuqNeQ==\n\
-----END RSA PRIVATE KEY-----\n";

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
        let dir = TempDir::new("paraph-auth-pg");
        let data_dir = dir.path.join("data");
        let log_file = dir.path.join("postgres.log");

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
            .expect("invoke initdb");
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
        assert!(
            start.status.success(),
            "pg_ctl start failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&start.stdout),
            String::from_utf8_lossy(&start.stderr)
        );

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
        let _ = &self.dir;
    }
}

struct EphemeralSqlite {
    _dir: TempDir,
    url: String,
}

impl EphemeralSqlite {
    fn create() -> Self {
        let dir = TempDir::new("paraph-auth-sq");
        let db_path = dir.path.join("paraph.db");
        let url = format!("sqlite://{}", db_path.display());
        Self { _dir: dir, url }
    }

    fn url(&self) -> &str {
        &self.url
    }
}

// ---- In-Process RS256 OIDC Mock Provider ----

#[derive(Clone)]
struct MockOidcIdentity {
    sub: String,
    email: String,
    email_verified: Option<bool>,
    name: String,
    groups: Vec<String>,
    override_nonce: Option<String>,
}

struct IssuedAuthCode {
    nonce: String,
    code_challenge: String,
    redirect_uri: String,
    identity: MockOidcIdentity,
}

struct MockOidcState {
    issuer: String,
    client_id: String,
    signing_key: CoreRsaPrivateSigningKey,
    next_identity: Mutex<MockOidcIdentity>,
    codes: Mutex<HashMap<String, IssuedAuthCode>>,
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    state: String,
    nonce: String,
    code_challenge: String,
    code_challenge_method: String,
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    code: String,
    redirect_uri: String,
    code_verifier: String,
}

async fn start_mock_oidc_provider(client_id: &str) -> (String, Arc<MockOidcState>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock oidc port");
    let addr = listener.local_addr().expect("mock oidc addr");
    let issuer = format!("http://{addr}");

    let signing_key = CoreRsaPrivateSigningKey::from_pem(
        TEST_OIDC_RSA_PKCS1_PEM,
        Some(JsonWebKeyId::new("test-rs256-kid-1".to_owned())),
    )
    .expect("load test RSA private key");

    let state = Arc::new(MockOidcState {
        issuer: issuer.clone(),
        client_id: client_id.to_owned(),
        signing_key,
        next_identity: Mutex::new(MockOidcIdentity {
            sub: "sub-alice".to_owned(),
            email: "alice@example.com".to_owned(),
            email_verified: Some(true),
            name: "Alice Lin".to_owned(),
            groups: vec!["paraph-users".to_owned()],
            override_nonce: None,
        }),
        codes: Mutex::new(HashMap::new()),
    });

    let router = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(|State(st): State<Arc<MockOidcState>>| async move {
                Json(json!({
                    "issuer": st.issuer,
                    "authorization_endpoint": format!("{}/authorize", st.issuer),
                    "token_endpoint": format!("{}/token", st.issuer),
                    "jwks_uri": format!("{}/jwks", st.issuer),
                    "response_types_supported": ["code"],
                    "subject_types_supported": ["public"],
                    "id_token_signing_alg_values_supported": ["RS256"],
                    "code_challenge_methods_supported": ["S256"]
                }))
            }),
        )
        .route(
            "/jwks",
            get(|State(st): State<Arc<MockOidcState>>| async move {
                let jwks = CoreJsonWebKeySet::new(vec![st.signing_key.as_verification_key()]);
                Json(jwks)
            }),
        )
        .route(
            "/authorize",
            get(
                |State(st): State<Arc<MockOidcState>>, Query(q): Query<AuthorizeQuery>| async move {
                    assert_eq!(q.client_id, st.client_id);
                    assert_eq!(
                        q.code_challenge_method, "S256",
                        "OIDC client must enforce PKCE S256"
                    );
                    assert!(!q.code_challenge.is_empty());
                    assert!(!q.nonce.is_empty());
                    assert!(!q.state.is_empty());

                    let identity = st.next_identity.lock().unwrap().clone();
                    let code = format!("code_{}", Uuid::now_v7().simple());
                    st.codes.lock().unwrap().insert(
                        code.clone(),
                        IssuedAuthCode {
                            nonce: q.nonce,
                            code_challenge: q.code_challenge,
                            redirect_uri: q.redirect_uri.clone(),
                            identity,
                        },
                    );
                    let sep = if q.redirect_uri.contains('?') {
                        '&'
                    } else {
                        '?'
                    };
                    let loc = format!("{}{sep}code={code}&state={}", q.redirect_uri, q.state);
                    (StatusCode::FOUND, [(axum::http::header::LOCATION, loc)]).into_response()
                },
            ),
        )
        .route(
            "/token",
            post(
                |State(st): State<Arc<MockOidcState>>, Form(form): Form<TokenForm>| async move {
                    if form.grant_type != "authorization_code" {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "unsupported_grant_type" })),
                        )
                            .into_response();
                    }
                    let Some(issued) = st.codes.lock().unwrap().remove(&form.code) else {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "invalid_grant" })),
                        )
                            .into_response();
                    };
                    if issued.redirect_uri != form.redirect_uri {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "invalid_grant" })),
                        )
                            .into_response();
                    }

                    // Verify PKCE S256: BASE64URL_NOPAD(SHA256(code_verifier)) == code_challenge.
                    let digest = Sha256::digest(form.code_verifier.as_bytes());
                    let computed = base64url_nopad(&digest);
                    if computed != issued.code_challenge {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "error": "invalid_grant",
                                "error_description": "PKCE S256 verification failed"
                            })),
                        )
                            .into_response();
                    }

                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_secs() as i64;
                    let nonce_to_sign = issued
                        .identity
                        .override_nonce
                        .clone()
                        .unwrap_or(issued.nonce);

                    let mut claims_json = json!({
                        "iss": st.issuer,
                        "sub": issued.identity.sub,
                        "aud": [st.client_id],
                        "exp": now_secs + 3600,
                        "iat": now_secs,
                        "nonce": nonce_to_sign,
                        "email": issued.identity.email,
                        "name": issued.identity.name,
                        "groups": issued.identity.groups,
                    });
                    if let Some(ev) = issued.identity.email_verified {
                        claims_json["email_verified"] = json!(ev);
                    }
                    let claims: IdTokenClaims<GroupAdditionalClaims, CoreGenderClaim> =
                        serde_json::from_value(claims_json).expect("build IdTokenClaims");

                    let access_token = AccessToken::new(format!("at_{}", Uuid::now_v7().simple()));
                    let id_token: IdToken<
                        GroupAdditionalClaims,
                        CoreGenderClaim,
                        CoreJweContentEncryptionAlgorithm,
                        CoreJwsSigningAlgorithm,
                    > = IdToken::new(
                        claims,
                        &st.signing_key,
                        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
                        Some(&access_token),
                        None,
                    )
                    .expect("sign RS256 ID token");

                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": access_token.secret(),
                            "token_type": "Bearer",
                            "expires_in": 3600,
                            "id_token": id_token.to_string(),
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(Arc::clone(&state));

    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    (issuer, state)
}

fn base64url_nopad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

// ---- Raw HTTP + Cookie Jar + Raw WebSocket Helpers ----

#[derive(Default, Clone)]
struct CookieJar {
    cookies: HashMap<String, String>,
}

impl CookieJar {
    fn absorb_set_cookies(&mut self, set_cookies: &[String]) {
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

    fn header_value(&self) -> Option<String> {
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

    fn get(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }
}

struct HttpResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn json(&self) -> JsonValue {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "invalid json ({}): {e}; body={}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    jar: Option<&mut CookieJar>,
    json_body: Option<&JsonValue>,
) -> HttpResp {
    http_req_with_headers(addr, method, path, jar, json_body, &[]).await
}

async fn http_req_with_headers(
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
    let mut stream = TcpStream::connect(addr).await.expect("connect http");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if json_body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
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
        stream.write_all(&body_bytes).await.unwrap();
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

async fn perform_oidc_login(
    paraph_addr: SocketAddr,
    mock_addr: SocketAddr,
    jar: &mut CookieJar,
    next_query: Option<&str>,
) -> HttpResp {
    let login_path = match next_query {
        Some(next) => format!("/api/v1/auth/oidc/login?next={next}"),
        None => "/api/v1/auth/oidc/login".to_owned(),
    };
    let r1 = http_req(paraph_addr, "GET", &login_path, Some(jar), None).await;
    assert_eq!(r1.status, 303, "expected 303 redirect to OIDC authorize");
    assert!(
        jar.get("__Host-paraph_oidc_state").is_some(),
        "expected __Host-paraph_oidc_state cookie"
    );
    let auth_url = r1.header("location").expect("Location header").to_owned();
    let mock_prefix = format!("http://{mock_addr}");
    let auth_path_and_query = auth_url
        .strip_prefix(&mock_prefix)
        .expect("authorize URL points to mock OIDC provider");

    let r2 = http_req(mock_addr, "GET", auth_path_and_query, None, None).await;
    assert_eq!(r2.status, 302, "mock /authorize must redirect back");
    let cb_url = r2.header("location").expect("callback Location").to_owned();
    let paraph_prefix = format!("http://{paraph_addr}");
    let cb_path_and_query = cb_url
        .strip_prefix(&paraph_prefix)
        .expect("callback URL points back to paraph");

    http_req(paraph_addr, "GET", cb_path_and_query, Some(jar), None).await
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
    async fn connect(addr: SocketAddr, path: &str, jar: Option<&CookieJar>) -> Result<Self, u16> {
        Self::connect_with_origin(addr, path, jar, None).await
    }

    async fn connect_with_origin(
        addr: SocketAddr,
        path: &str,
        jar: Option<&CookieJar>,
        origin: Option<&str>,
    ) -> Result<Self, u16> {
        let mut stream = TcpStream::connect(addr).await.expect("connect ws");
        let cookie_line = jar
            .and_then(|j| j.header_value())
            .map(|c| format!("Cookie: {c}\r\n"))
            .unwrap_or_default();
        let origin_line = origin
            .map(|o| format!("Origin: {o}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             {origin_line}\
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
        self.stream.write_all(&frame).await.unwrap();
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

async fn handshake_ws_auth(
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
            (MSG_SYNC, SYNC_STEP_1) | (MSG_EPHEMERAL, 0x00) => {}
            (MSG_SYNC, SYNC_STEP_2) => {
                doc.import(&frame[10..]).unwrap();
                synced = true;
            }
            other => panic!("unexpected handshake frame: {other:?}"),
        }
    }
    (ws, auth.unwrap(), doc)
}

fn make_raw_text_mutation(doc: &LoroDoc, snippet: &str) -> Vec<u8> {
    let prev = doc.oplog_vv();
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
    doc.export(ExportMode::updates(&prev)).unwrap()
}

fn make_raw_delete_mutation(doc: &LoroDoc) -> Vec<u8> {
    let prev = doc.oplog_vv();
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
        text.delete(0, 4).unwrap();
        doc.commit();
    }
    doc.export(ExportMode::updates(&prev)).unwrap()
}

// ---- Startup Guard Tests (Binary CLI) ----

#[test]
fn serve_binary_refuses_unconfigured_auth_and_non_loopback_dev_open_access() {
    let bin = env!("CARGO_BIN_EXE_paraph");
    let sq = EphemeralSqlite::create();

    // 1. No auth configured at all -> exits non-zero with clear remediation.
    let out = Command::new(bin)
        .arg("serve")
        .env_clear()
        .env("PARAPH__SERVER__LISTEN", "127.0.0.1:0")
        .env("PARAPH__DB__URL", sq.url())
        .output()
        .expect("run paraph serve unconfigured");
    assert!(
        !out.status.success(),
        "unconfigured serve must exit non-zero"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("PARAPH__OIDC__*"), "got: {combined}");
    assert!(
        combined.contains("PARAPH__AUTH__LOCAL_ADMIN_"),
        "got: {combined}"
    );
    assert!(
        combined.contains("PARAPH__AUTH__DEV_OPEN_ACCESS=true"),
        "got: {combined}"
    );

    // 2. disable_local=true without OIDC -> exits non-zero.
    let out_disabled = Command::new(bin)
        .arg("serve")
        .env_clear()
        .env("PARAPH__SERVER__LISTEN", "127.0.0.1:0")
        .env("PARAPH__DB__URL", sq.url())
        .env("PARAPH__AUTH__DISABLE_LOCAL", "true")
        .env("PARAPH__AUTH__LOCAL_ADMIN_EMAIL", "admin@example.com")
        .env("PARAPH__AUTH__LOCAL_ADMIN_PASSWORD", "secret123")
        .output()
        .expect("run paraph serve disable_local without oidc");
    assert!(
        !out_disabled.status.success(),
        "disable_local without OIDC must exit non-zero"
    );

    // 3. dev_open_access=true on non-loopback address -> exits non-zero.
    let out_non_loopback = Command::new(bin)
        .arg("serve")
        .env_clear()
        .env("PARAPH__SERVER__LISTEN", "0.0.0.0:0")
        .env("PARAPH__DB__URL", sq.url())
        .env("PARAPH__AUTH__DEV_OPEN_ACCESS", "true")
        .output()
        .expect("run paraph serve non-loopback dev_open_access");
    assert!(
        !out_non_loopback.status.success(),
        "non-loopback dev_open_access must exit non-zero"
    );
}

// ---- Shared Dual-Backend Auth, Share Links, ACLs & Live WS Suite ----

async fn run_full_auth_and_acl_suite(db_url: &str, expected_backend: &str) {
    let (mock_issuer, mock_state) = start_mock_oidc_provider("paraph-client").await;
    let mock_addr: SocketAddr = mock_issuer
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let mut cfg = Config::default();
    cfg.app.public_url = format!("http://{addr}");
    cfg.db.url = db_url.to_owned();
    cfg.oidc = Some(OidcConfig {
        issuer_url: mock_issuer.clone(),
        client_id: "paraph-client".to_owned(),
        client_secret: Some("paraph-secret".to_owned()),
        allowed_groups: vec!["paraph-users".to_owned()],
        scopes: vec![
            "openid".to_owned(),
            "email".to_owned(),
            "profile".to_owned(),
            "groups".to_owned(),
        ],
    });
    cfg.auth.local_admin_email = Some("admin@example.com".to_owned());
    cfg.auth.local_admin_password = Some("BreakGlassPass!2026".to_owned());
    cfg.auth.disable_local = false;
    cfg.auth.dev_open_access = false;
    cfg.validate_for_serve().expect("valid auth config");

    let store = DbStore::connect(db_url).await.expect("connect db");
    assert_eq!(store.backend_name(), expected_backend);
    bootstrap_local_admin(&cfg, &store)
        .await
        .expect("bootstrap local admin");

    let (app, hub) = build_app(cfg.clone(), store.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // 1. Unauthenticated /auth/me & ACL rejections on docs and WS.
    let me_anon = http_req(addr, "GET", "/api/v1/auth/me", None, None).await;
    assert_eq!(me_anon.status, 200);
    assert_eq!(me_anon.header("cache-control"), Some("no-store"));
    let me_json = me_anon.json();
    assert_eq!(me_json["data"]["authenticated"], false);
    assert!(me_json["data"]["user"].is_null());
    assert_eq!(me_json["data"]["oidcEnabled"], true);
    assert_eq!(me_json["data"]["localAuthEnabled"], true);
    assert_eq!(me_json["data"]["devOpenAccess"], false);

    assert_eq!(
        http_req(addr, "GET", "/api/v1/docs", None, None)
            .await
            .status,
        401
    );
    assert_eq!(
        http_req(addr, "POST", "/api/v1/docs", None, Some(&json!({})))
            .await
            .status,
        401
    );
    assert_eq!(
        http_req(addr, "GET", "/api/v1/users?q=a", None, None)
            .await
            .status,
        401
    );
    assert!(matches!(
        RawWsClient::connect(addr, "/api/v1/docs/nonexistent/ws", None).await,
        Err(401)
    ));

    // Unsafe OIDC ?next= redirect must be rejected loudly.
    assert_eq!(
        http_req(
            addr,
            "GET",
            "/api/v1/auth/oidc/login?next=https://evil.example/phish",
            None,
            None
        )
        .await
        .status,
        400
    );
    assert_eq!(
        http_req(
            addr,
            "GET",
            "/api/v1/auth/oidc/login?next=//evil.example/phish",
            None,
            None
        )
        .await
        .status,
        400
    );

    for next in ["%09/d/welcome", "/d/welcome%0D", "%C2%A0/d/welcome"] {
        let response = http_req(
            addr,
            "GET",
            &format!("/api/v1/auth/oidc/login?next={next}"),
            None,
            None,
        )
        .await;
        assert_eq!(response.status, 400);
        assert_eq!(response.json()["error"]["code"], "INVALID_REDIRECT");
    }

    // 2. OIDC PKCE S256 login for Alice (allowed group).
    let mut alice_jar = CookieJar::default();
    let alice_cb = perform_oidc_login(addr, mock_addr, &mut alice_jar, Some("/d/welcome")).await;
    assert_eq!(alice_cb.status, 303);
    assert_eq!(alice_cb.header("location"), Some("/d/welcome"));
    assert!(
        alice_jar.get("__Host-paraph_session").is_some(),
        "expected __Host-paraph_session cookie"
    );
    assert!(
        alice_jar.get("__Host-paraph_oidc_state").is_none(),
        "OIDC state cookie must be cleared after callback"
    );
    let alice_me = http_req(addr, "GET", "/api/v1/auth/me", Some(&mut alice_jar), None)
        .await
        .json();
    assert_eq!(alice_me["data"]["authenticated"], true);
    assert_eq!(alice_me["data"]["user"]["email"], "alice@example.com");
    assert_eq!(alice_me["data"]["user"]["isInstanceAdmin"], false);
    let alice_id: Uuid = alice_me["data"]["user"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let mut collision_cfg = cfg.clone();
    collision_cfg.auth.local_admin_email = Some(" ALICE@example.com ".to_owned());
    let before_bootstrap = store
        .get_user_with_password_by_email("alice@example.com")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        bootstrap_local_admin(&collision_cfg, &store).await,
        Err(ServerError::Forbidden {
            code: "LOCAL_ADMIN_EMAIL_CONFLICT",
            ..
        })
    ));
    assert_eq!(
        store
            .get_user_with_password_by_email("alice@example.com")
            .await
            .unwrap()
            .unwrap(),
        before_bootstrap,
        "local admin bootstrap must leave the existing OIDC row untouched",
    );

    // 3. OIDC allowed_groups rejection, email_verified rejection, email collision rejection & wrong nonce rejection.
    {
        let mut id = mock_state.next_identity.lock().unwrap();
        *id = MockOidcIdentity {
            sub: "sub-outsider".to_owned(),
            email: "outsider@example.com".to_owned(),
            email_verified: Some(true),
            name: "Outsider".to_owned(),
            groups: vec!["other-group".to_owned()],
            override_nonce: None,
        };
    }
    let mut outsider_jar = CookieJar::default();
    let outsider_cb = perform_oidc_login(addr, mock_addr, &mut outsider_jar, None).await;
    assert_eq!(outsider_cb.status, 403);
    assert_eq!(outsider_cb.json()["error"]["code"], "GROUP_NOT_ALLOWED");
    assert!(outsider_jar.get("__Host-paraph_session").is_none());

    // Blocker 2a: email_verified = false AND missing email_verified must both be rejected!
    for ev_opt in [Some(false), None] {
        {
            let mut id = mock_state.next_identity.lock().unwrap();
            *id = MockOidcIdentity {
                sub: "sub-unverified".to_owned(),
                email: "unverified@example.com".to_owned(),
                email_verified: ev_opt,
                name: "Unverified".to_owned(),
                groups: vec!["paraph-users".to_owned()],
                override_nonce: None,
            };
        }
        let mut unv_jar = CookieJar::default();
        let unv_cb = perform_oidc_login(addr, mock_addr, &mut unv_jar, None).await;
        assert_eq!(
            unv_cb.status, 401,
            "email_verified={ev_opt:?} must be rejected with 401"
        );
        assert_eq!(unv_cb.json()["error"]["code"], "OIDC_EMAIL_UNVERIFIED");
        assert!(unv_jar.get("__Host-paraph_session").is_none());
    }

    // Blocker 2b: OIDC email takeover collision against existing OIDC user (Alice) AND local admin!
    for (attacker_sub, target_email) in [
        ("sub-attacker-alice", "alice@example.com"),
        ("sub-attacker-admin", "admin@example.com"),
    ] {
        {
            let mut id = mock_state.next_identity.lock().unwrap();
            *id = MockOidcIdentity {
                sub: attacker_sub.to_owned(),
                email: target_email.to_owned(),
                email_verified: Some(true),
                name: "Impersonator".to_owned(),
                groups: vec!["paraph-users".to_owned()],
                override_nonce: None,
            };
        }
        let mut att_jar = CookieJar::default();
        let att_cb = perform_oidc_login(addr, mock_addr, &mut att_jar, None).await;
        assert_eq!(
            att_cb.status, 403,
            "OIDC collision on '{target_email}' must fail with 403 OIDC_EMAIL_CONFLICT"
        );
        assert_eq!(att_cb.json()["error"]["code"], "OIDC_EMAIL_CONFLICT");
        assert!(att_jar.get("__Host-paraph_session").is_none());
    }

    // Wrong nonce must be rejected with 401 OIDC_TOKEN_INVALID.
    {
        let mut id = mock_state.next_identity.lock().unwrap();
        *id = MockOidcIdentity {
            sub: "sub-bob".to_owned(),
            email: "bob@example.com".to_owned(),
            email_verified: Some(true),
            name: "Bob Chen".to_owned(),
            groups: vec!["paraph-users".to_owned()],
            override_nonce: Some("wrong-nonce-value".to_owned()),
        };
    }
    let mut bad_nonce_jar = CookieJar::default();
    let bad_nonce_cb = perform_oidc_login(addr, mock_addr, &mut bad_nonce_jar, None).await;
    assert_eq!(bad_nonce_cb.status, 401);
    assert_eq!(bad_nonce_cb.json()["error"]["code"], "OIDC_TOKEN_INVALID");

    // Now sign in Bob cleanly.
    {
        let mut id = mock_state.next_identity.lock().unwrap();
        *id = MockOidcIdentity {
            sub: "sub-bob".to_owned(),
            email: "bob@example.com".to_owned(),
            email_verified: Some(true),
            name: "Bob Chen".to_owned(),
            groups: vec!["paraph-users".to_owned()],
            override_nonce: None,
        };
    }
    let mut bob_jar = CookieJar::default();
    let bob_cb = perform_oidc_login(addr, mock_addr, &mut bob_jar, None).await;
    assert_eq!(bob_cb.status, 303);
    let bob_me = http_req(addr, "GET", "/api/v1/auth/me", Some(&mut bob_jar), None)
        .await
        .json();
    let bob_id: Uuid = bob_me["data"]["user"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // 4. Local Admin Argon2id login + wrong password + logout revocation + disable_local check.
    for email in [
        "é".repeat(128),
        format!("{}admin@example.com", " ".repeat(254)),
    ] {
        let response = http_req(
            addr,
            "POST",
            "/api/v1/auth/local/login",
            None,
            Some(&json!({ "email": email, "password": "BreakGlassPass!2026" })),
        )
        .await;
        assert_eq!(response.status, 400);
        assert_eq!(response.json()["error"]["code"], "INVALID_INPUT");
    }

    let bad_pw = http_req(
        addr,
        "POST",
        "/api/v1/auth/local/login",
        None,
        Some(&json!({
            "email": "admin@example.com",
            "password": "WrongPassword!"
        })),
    )
    .await;
    assert_eq!(bad_pw.status, 401);
    assert_eq!(bad_pw.json()["error"]["code"], "INVALID_CREDENTIALS");

    let mut admin_jar = CookieJar::default();
    let ok_admin = http_req(
        addr,
        "POST",
        "/api/v1/auth/local/login",
        Some(&mut admin_jar),
        Some(&json!({
            "email": "admin@example.com",
            "password": "BreakGlassPass!2026"
        })),
    )
    .await;
    assert_eq!(ok_admin.status, 200);
    assert_eq!(ok_admin.json()["data"]["user"]["isInstanceAdmin"], true);

    // Test logout revokes session server-side even if old cookie is replayed.
    let mut temp_admin_jar = CookieJar::default();
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/auth/local/login",
            Some(&mut temp_admin_jar),
            Some(&json!({
                "email": "admin@example.com",
                "password": "BreakGlassPass!2026"
            })),
        )
        .await
        .status,
        200
    );
    let stale_cookie_jar = temp_admin_jar.clone();
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/auth/logout",
            Some(&mut temp_admin_jar),
            None
        )
        .await
        .status,
        200
    );
    assert!(temp_admin_jar.get("__Host-paraph_session").is_none());
    let mut replay_jar = stale_cookie_jar;
    let replayed_me = http_req(addr, "GET", "/api/v1/auth/me", Some(&mut replay_jar), None)
        .await
        .json();
    assert_eq!(
        replayed_me["data"]["authenticated"], false,
        "revoked session token must not authenticate on replay"
    );

    for (disabled, configured_email, expected_status, expected_code) in [
        (true, Some("admin@example.com"), 403, "LOCAL_AUTH_DISABLED"),
        (false, None, 401, "INVALID_CREDENTIALS"),
        (
            false,
            Some("replacement@example.com"),
            401,
            "INVALID_CREDENTIALS",
        ),
    ] {
        let mut disabled_cfg = cfg.clone();
        disabled_cfg.auth.disable_local = disabled;
        disabled_cfg.auth.local_admin_email = configured_email.map(str::to_owned);
        if configured_email.is_none() {
            disabled_cfg.auth.local_admin_password = None;
        }
        let (disabled_app, disabled_hub) = build_app(disabled_cfg, store.clone());
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let d_addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                l,
                disabled_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let resp = http_req(
            d_addr,
            "POST",
            "/api/v1/auth/local/login",
            None,
            Some(&json!({
                "email": "admin@example.com",
                "password": "BreakGlassPass!2026"
            })),
        )
        .await;
        assert_eq!(resp.status, expected_status);
        assert_eq!(resp.json()["error"]["code"], expected_code);
        assert!(resp.set_cookies().is_empty());
        disabled_hub.shutdown_all().await;
        server.abort();
    }

    // 5. Document ACLs & Member Management.
    let create_res = http_req(
        addr,
        "POST",
        "/api/v1/docs",
        Some(&mut alice_jar),
        Some(&json!({
            "title": "Security RFC",
            "slug": "security-rfc",
            "tags": ["security"]
        })),
    )
    .await;
    assert_eq!(create_res.status, 201);
    let doc_json = create_res.json();
    let doc_id: Uuid = doc_json["data"]["id"].as_str().unwrap().parse().unwrap();
    let doc_slug = doc_json["data"]["slug"].as_str().unwrap().to_owned();
    assert_eq!(doc_json["data"]["effectiveRole"], "owner");

    // Bob cannot view, patch, trash, or WS-connect to Alice's private doc.
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}"),
            Some(&mut bob_jar),
            None
        )
        .await
        .status,
        403
    );
    assert_eq!(
        http_req(
            addr,
            "PATCH",
            &format!("/api/v1/docs/{doc_id}"),
            Some(&mut bob_jar),
            Some(&json!({ "title": "Hijacked" })),
        )
        .await
        .status,
        403
    );
    assert!(matches!(
        RawWsClient::connect(addr, &format!("/api/v1/docs/{doc_id}/ws"), Some(&bob_jar)).await,
        Err(403)
    ));

    // User search returns Bob.
    let users_res = http_req(
        addr,
        "GET",
        "/api/v1/users?q=bob",
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(users_res.status, 200);
    let user_items = users_res.json()["data"]["items"]
        .as_array()
        .unwrap()
        .clone();
    assert!(user_items.iter().any(|u| u["email"] == "bob@example.com"));

    // Owner seeds baseline prose via WS so Suggest forged-delete has baseline text to attack.
    {
        let (mut alice_ws, alice_auth, alice_doc) =
            handshake_ws_auth(addr, &doc_id.to_string(), &alice_jar).await;
        assert_eq!(alice_auth.role, Role::Owner);
        let delta = make_raw_text_mutation(&alice_doc, "Confidential baseline text.");
        alice_ws.send_binary(&encode_sync_update(0, &delta)).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        alice_ws.send_close().await;
    }

    // Alice adds Bob as `view` member; verify Bob can read but not edit/manage.
    let add_bob = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{doc_id}/members"),
        Some(&mut alice_jar),
        Some(&json!({ "userId": bob_id, "role": "view" })),
    )
    .await;
    assert_eq!(add_bob.status, 201);
    let bob_doc_get = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}"),
        Some(&mut bob_jar),
        None,
    )
    .await;
    assert_eq!(bob_doc_get.status, 200);
    assert_eq!(bob_doc_get.json()["data"]["effectiveRole"], "view");
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}/members"),
            Some(&mut bob_jar),
            None
        )
        .await
        .status,
        200
    );
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}/share-links"),
            Some(&mut bob_jar),
            None
        )
        .await
        .status,
        403
    );
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}/audit-logs"),
            Some(&mut bob_jar),
            None
        )
        .await
        .status,
        403
    );

    // Owner cannot be removed from doc.
    let rm_owner = http_req(
        addr,
        "DELETE",
        &format!("/api/v1/docs/{doc_id}/members/{alice_id}"),
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(rm_owner.status, 400);
    assert_eq!(rm_owner.json()["error"]["code"], "CANNOT_REMOVE_OWNER");

    // 6. Share Link: View link -> 303 redirect strips token -> forged WS write -> audit_logs -> revoke -> 4401!
    let view_link_res = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{doc_id}/share-links"),
        Some(&mut alice_jar),
        Some(&json!({
            "label": "External Viewers",
            "role": "view",
            "expiresInSecs": 3600
        })),
    )
    .await;
    assert_eq!(view_link_res.status, 201);
    let view_link_json = view_link_res.json();
    let view_link_id: Uuid = view_link_json["data"]["link"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let view_raw_token = view_link_json["data"]["rawToken"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(view_raw_token.starts_with("sl_"));
    assert_eq!(view_raw_token.len(), 35);

    // Subsequent GET /share-links must NEVER return rawToken or url.
    let list_links = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}/share-links"),
        Some(&mut alice_jar),
        None,
    )
    .await
    .json();
    let first_listed = &list_links["data"]["items"][0];
    assert!(first_listed.get("rawToken").is_none());
    assert!(first_listed.get("tokenHash").is_none());

    // Incognito guest redeems /s/sl_... -> 303 -> /d/{slug} + __Host-paraph_cap_{docId}.
    let mut guest_jar = CookieJar::default();
    let redeem_res = http_req(
        addr,
        "GET",
        &format!("/s/{view_raw_token}"),
        Some(&mut guest_jar),
        None,
    )
    .await;
    assert_eq!(redeem_res.status, 303);
    assert_eq!(
        redeem_res.header("location"),
        Some(format!("/d/{doc_slug}").as_str())
    );
    assert_eq!(redeem_res.header("cache-control"), Some("no-store"));
    assert_eq!(redeem_res.header("referrer-policy"), Some("no-referrer"));
    // Minor 13: Anonymous link guest can read the doc (200) with a `cap_...` grant cookie,
    // but MUST be blocked from enumerating member identities/emails (403)!
    let cap_val = guest_jar
        .get(&format!("__Host-paraph_cap_{doc_id}"))
        .expect("expected __Host-paraph_cap_{docId} cookie")
        .to_owned();
    assert!(
        cap_val.starts_with("cap_") && cap_val != view_raw_token,
        "capability cookie must contain minted cap_ grant token, never raw sl_ token; got '{cap_val}'"
    );
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}"),
            Some(&mut guest_jar),
            None
        )
        .await
        .status,
        200
    );
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/api/v1/docs/{doc_id}/members"),
            Some(&mut guest_jar),
            None
        )
        .await
        .status,
        403,
        "anonymous capability-link guest must not enumerate document members"
    );

    // Major 5: Cross-Site WebSocket Hijacking (CSWSH) Origin check rejects foreign Origin with 403,
    // while allowing exact app.public_url Origin.
    assert!(
        matches!(
            RawWsClient::connect_with_origin(
                addr,
                &format!("/api/v1/docs/{doc_id}/ws"),
                Some(&alice_jar),
                Some("https://evil.example.com"),
            )
            .await,
            Err(403)
        ),
        "mismatched WebSocket Origin header must be rejected with 403"
    );
    {
        let mut good_origin_ws = RawWsClient::connect_with_origin(
            addr,
            &format!("/api/v1/docs/{doc_id}/ws"),
            Some(&alice_jar),
            Some(&format!("http://{addr}")),
        )
        .await
        .expect("exact public_url Origin must succeed");
        good_origin_ws.send_close().await;
    }

    // Nit 18: list_docs populates effectiveRole (owner for Alice, view for Bob).
    let alice_list = http_req(addr, "GET", "/api/v1/docs", Some(&mut alice_jar), None)
        .await
        .json();
    let alice_item = alice_list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == doc_id.to_string())
        .expect("doc in Alice list");
    assert_eq!(alice_item["effectiveRole"], "owner");
    let bob_list = http_req(addr, "GET", "/api/v1/docs", Some(&mut bob_jar), None)
        .await
        .json();
    let bob_item = bob_list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == doc_id.to_string())
        .expect("doc in Bob list");
    assert_eq!(bob_item["effectiveRole"], "view");

    // Guest connects over WS (role=view), sends forged MsgSync/Update -> ERR_READ_ONLY + audit_logs!
    let (mut guest_ws, guest_auth, guest_doc) =
        handshake_ws_auth(addr, &doc_slug, &guest_jar).await;
    assert_eq!(guest_auth.role, Role::View);
    let forged_view_delta = make_raw_text_mutation(&guest_doc, "ILLEGAL VIEW WRITE");
    guest_ws
        .send_binary(&encode_sync_update(0, &forged_view_delta))
        .await;
    let err_frame = guest_ws.recv_binary().await;
    assert_eq!(err_frame[0], MSG_AUTH_STATUS);
    let err_payload: AuthStatusPayload = serde_json::from_slice(&err_frame[2..]).unwrap();
    assert_eq!(err_payload.error_code.as_deref(), Some("ERR_READ_ONLY"));

    // Revoke view link -> guest's live WS immediately gets ERR_ACCESS_REVOKED + Close(4401)!
    let revoke_res = http_req(
        addr,
        "DELETE",
        &format!("/api/v1/docs/{doc_id}/share-links/{view_link_id}"),
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(revoke_res.status, 200);

    let mut saw_revoked_status = false;
    loop {
        match guest_ws.recv_next().await {
            WsFrame::Binary(f) if f[0] == MSG_AUTH_STATUS => {
                let p: AuthStatusPayload = serde_json::from_slice(&f[2..]).unwrap();
                if p.error_code.as_deref() == Some("ERR_ACCESS_REVOKED") {
                    saw_revoked_status = true;
                }
            }
            WsFrame::Binary(_) => {}
            WsFrame::Close(code) => {
                assert_eq!(code, 4401, "revoked link must close live WS with 4401");
                break;
            }
        }
    }
    assert!(
        saw_revoked_status,
        "expected MsgAuthStatus(ERR_ACCESS_REVOKED) before Close(4401)"
    );

    // Re-redeeming revoked link returns 410 SHARE_LINK_REVOKED.
    let revoked_redeem = http_req(addr, "GET", &format!("/s/{view_raw_token}"), None, None).await;
    assert_eq!(revoked_redeem.status, 410);
    assert_eq!(revoked_redeem.json()["error"]["code"], "SHARE_LINK_REVOKED");

    // 7. Share Link with require_login = true & role = suggest -> MAX(member_role=view, link_role=suggest) == suggest!
    let req_login_res = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{doc_id}/share-links"),
        Some(&mut alice_jar),
        Some(&json!({
            "label": "Logged-In Suggestors",
            "role": "suggest",
            "requireLogin": true
        })),
    )
    .await;
    assert_eq!(req_login_res.status, 201);

    {
        let mut no_oidc_cfg = cfg.clone();
        no_oidc_cfg.oidc = None;
        let (no_oidc_app, no_oidc_hub) = build_app(no_oidc_cfg, store.clone());
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let no_oidc_addr = l.local_addr().unwrap();
        let no_oidc_server = tokio::spawn(async move {
            let _ = axum::serve(
                l,
                no_oidc_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let no_oidc_res = http_req(
            no_oidc_addr,
            "POST",
            &format!("/api/v1/docs/{doc_id}/share-links"),
            Some(&mut alice_jar),
            Some(&json!({
                "label": "No OIDC",
                "role": "view",
                "requireLogin": true
            })),
        )
        .await;
        assert_eq!(no_oidc_res.status, 400);
        assert_eq!(no_oidc_res.json()["error"]["code"], "OIDC_NOT_CONFIGURED");
        no_oidc_hub.shutdown_all().await;
        no_oidc_server.abort();
    }

    let req_login_json = req_login_res.json();
    let req_login_id: Uuid = req_login_json["data"]["link"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let req_login_token = req_login_json["data"]["rawToken"]
        .as_str()
        .unwrap()
        .to_owned();

    // Unauthenticated hit to /s/{token} -> 303 /login?next=/s/resume with pending cookie, NEVER token in URL!
    let mut flow_jar = CookieJar::default();
    let gate_res = http_req(
        addr,
        "GET",
        &format!("/s/{req_login_token}"),
        Some(&mut flow_jar),
        None,
    )
    .await;
    assert_eq!(gate_res.status, 303);
    let gate_loc = gate_res.header("location").unwrap();
    assert_eq!(gate_loc, "/login?next=/s/resume&oidc=required");
    assert!(
        !gate_loc.contains("sl_"),
        "token must never appear in Location"
    );
    assert!(flow_jar.get("__Host-paraph_pending_link").is_some());

    let mut local_only_jar = admin_jar.clone();
    let local_gate = http_req(
        addr,
        "GET",
        &format!("/s/{req_login_token}"),
        Some(&mut local_only_jar),
        None,
    )
    .await;
    assert_eq!(local_gate.status, 303);
    assert_eq!(local_gate.header("location"), Some(gate_loc));
    let local_resume = http_req(addr, "GET", "/s/resume", Some(&mut local_only_jar), None).await;
    assert_eq!(local_resume.header("location"), Some(gate_loc));
    let local_unlock = http_req(
        addr,
        "POST",
        "/api/v1/share-links/unlock",
        Some(&mut local_only_jar),
        Some(&json!({ "password": "unused" })),
    )
    .await;
    assert_eq!(local_unlock.status, 401);
    assert!(local_only_jar
        .get(&format!("__Host-paraph_cap_{doc_id}"))
        .is_none());
    assert_eq!(
        store
            .lookup_share_link_by_id(req_login_id)
            .await
            .unwrap()
            .unwrap()
            .use_count,
        0
    );

    // Now Bob (logged in, member_role = view) carries the pending link cookie to /s/resume!
    bob_jar.cookies.insert(
        "__Host-paraph_pending_link".to_owned(),
        flow_jar
            .get("__Host-paraph_pending_link")
            .unwrap()
            .to_owned(),
    );
    let resume_res = http_req(addr, "GET", "/s/resume", Some(&mut bob_jar), None).await;
    assert_eq!(resume_res.status, 303);
    assert_eq!(
        resume_res.header("location"),
        Some(format!("/d/{doc_slug}").as_str())
    );
    assert!(bob_jar.get("__Host-paraph_pending_link").is_none());

    let oidc_cap_name = format!("__Host-paraph_cap_{doc_id}");
    local_only_jar.cookies.insert(
        oidc_cap_name.clone(),
        bob_jar.get(&oidc_cap_name).unwrap().to_owned(),
    );
    let local_grant_access = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}"),
        Some(&mut local_only_jar),
        None,
    )
    .await;
    assert_eq!(local_grant_access.status, 403);
    assert!(matches!(
        RawWsClient::connect(
            addr,
            &format!("/api/v1/docs/{doc_id}/ws"),
            Some(&local_only_jar)
        )
        .await,
        Err(403)
    ));

    // Effective role precedence: MAX(member=view, link=suggest) == suggest!
    let bob_elevated = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}"),
        Some(&mut bob_jar),
        None,
    )
    .await
    .json();
    assert_eq!(bob_elevated["data"]["effectiveRole"], "suggest");

    // Forged Suggest write (raw baseline deletion) over WS -> Close(4403) + sync.auth_violation in audit_logs!
    {
        let (mut bob_ws, bob_auth, bob_doc) =
            handshake_ws_auth(addr, &doc_id.to_string(), &bob_jar).await;
        assert_eq!(bob_auth.role, Role::Suggest);
        let forged_del = make_raw_delete_mutation(&bob_doc);
        bob_ws
            .send_binary(&encode_sync_update(0, &forged_del))
            .await;
        loop {
            match bob_ws.recv_next().await {
                WsFrame::Close(code) => {
                    assert_eq!(code, 4403, "forged Suggest delete must close with 4403");
                    break;
                }
                WsFrame::Binary(_) => {}
            }
        }
    }

    // Revoke the suggest link so Bob's role relies purely on doc_members again.
    assert_eq!(
        http_req(
            addr,
            "DELETE",
            &format!("/api/v1/docs/{doc_id}/share-links/{req_login_id}"),
            Some(&mut alice_jar),
            None,
        )
        .await
        .status,
        200
    );

    // 8. Live Role Downgrade (Edit -> Suggest -> View) via MsgAuthStatus WITHOUT dropping socket,
    //    followed by Member Removal -> Immediate Close(4401)!
    assert_eq!(
        http_req(
            addr,
            "PATCH",
            &format!("/api/v1/docs/{doc_id}/members/{bob_id}"),
            Some(&mut alice_jar),
            Some(&json!({ "role": "edit" })),
        )
        .await
        .status,
        200
    );

    let (mut bob_live_ws, bob_live_auth, _bob_live_doc) =
        handshake_ws_auth(addr, &doc_id.to_string(), &bob_jar).await;
    assert_eq!(bob_live_auth.role, Role::Edit);
    assert!(bob_live_auth.can_edit);

    // Downgrade Edit -> Suggest while connected!
    assert_eq!(
        http_req(
            addr,
            "PATCH",
            &format!("/api/v1/docs/{doc_id}/members/{bob_id}"),
            Some(&mut alice_jar),
            Some(&json!({ "role": "suggest" })),
        )
        .await
        .status,
        200
    );
    let downgrade_frame = loop {
        let f = bob_live_ws.recv_binary().await;
        if f[0] == MSG_AUTH_STATUS {
            break f;
        }
    };
    let downgraded: AuthStatusPayload = serde_json::from_slice(&downgrade_frame[2..]).unwrap();
    assert_eq!(downgraded.role, Role::Suggest);
    assert!(!downgraded.can_edit);
    assert!(downgraded.can_suggest);
    assert!(downgraded.error_code.is_none());

    // Remove Bob completely -> immediate ERR_ACCESS_REVOKED + Close(4401)!
    assert_eq!(
        http_req(
            addr,
            "DELETE",
            &format!("/api/v1/docs/{doc_id}/members/{bob_id}"),
            Some(&mut alice_jar),
            None,
        )
        .await
        .status,
        200
    );
    let mut bob_got_revoked = false;
    loop {
        match bob_live_ws.recv_next().await {
            WsFrame::Binary(f) if f[0] == MSG_AUTH_STATUS => {
                let p: AuthStatusPayload = serde_json::from_slice(&f[2..]).unwrap();
                if p.error_code.as_deref() == Some("ERR_ACCESS_REVOKED") {
                    bob_got_revoked = true;
                }
            }
            WsFrame::Binary(_) => {}
            WsFrame::Close(code) => {
                assert_eq!(code, 4401, "removed member must close live WS with 4401");
                break;
            }
        }
    }
    assert!(bob_got_revoked);

    // 9. Password-Protected Share Link + max_uses = 1 + unlock flow!
    let pw_link_res = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{doc_id}/share-links"),
        Some(&mut alice_jar),
        Some(&json!({
            "label": "One-Time Password Link",
            "role": "comment",
            "password": "LinkSecret#42",
            "maxUses": 1
        })),
    )
    .await;
    assert_eq!(pw_link_res.status, 201);
    let pw_token = pw_link_res.json()["data"]["rawToken"]
        .as_str()
        .unwrap()
        .to_owned();

    // Blocker 1: Raw `sl_...` token placed directly into `__Host-paraph_cap_{docId}` MUST be rejected
    // BEFORE password unlock AND on exhausted max_uses=1 links!
    {
        let mut forged_raw_jar = CookieJar::default();
        forged_raw_jar
            .cookies
            .insert(format!("__Host-paraph_cap_{doc_id}"), pw_token.clone());
        assert_eq!(
            http_req(
                addr,
                "GET",
                &format!("/api/v1/docs/{doc_id}"),
                Some(&mut forged_raw_jar),
                None,
            )
            .await
            .status,
            401,
            "raw sl_ token in cap cookie must NEVER bypass password gate"
        );
        assert!(
            matches!(
                RawWsClient::connect(
                    addr,
                    &format!("/api/v1/docs/{doc_id}/ws"),
                    Some(&forged_raw_jar)
                )
                .await,
                Err(401)
            ),
            "raw sl_ token in cap cookie must NEVER open WebSocket before unlock"
        );
    }

    let mut pw_guest_jar = CookieJar::default();
    let pw_visit = http_req(
        addr,
        "GET",
        &format!("/s/{pw_token}"),
        Some(&mut pw_guest_jar),
        None,
    )
    .await;
    assert_eq!(pw_visit.status, 303);
    assert_eq!(pw_visit.header("location"), Some("/link-password"));
    assert!(pw_guest_jar.get("__Host-paraph_pending_link").is_some());

    // Wrong password -> 403 INVALID_LINK_PASSWORD.
    let bad_unlock = http_req(
        addr,
        "POST",
        "/api/v1/share-links/unlock",
        Some(&mut pw_guest_jar),
        Some(&json!({ "password": "wrong" })),
    )
    .await;
    assert_eq!(bad_unlock.status, 403);
    assert_eq!(bad_unlock.json()["error"]["code"], "INVALID_LINK_PASSWORD");

    // Correct password -> 200 OK + redirectTo + cap cookie + clears pending cookie.
    let ok_unlock = http_req(
        addr,
        "POST",
        "/api/v1/share-links/unlock",
        Some(&mut pw_guest_jar),
        Some(&json!({ "password": "LinkSecret#42" })),
    )
    .await;
    assert_eq!(ok_unlock.status, 200);
    assert_eq!(
        ok_unlock.json()["data"]["redirectTo"],
        format!("/d/{doc_slug}")
    );
    assert!(pw_guest_jar.get("__Host-paraph_pending_link").is_none());
    let unlocked_cap = pw_guest_jar
        .get(&format!("__Host-paraph_cap_{doc_id}"))
        .expect("expected minted cap_ grant cookie after unlock")
        .to_owned();
    assert!(
        unlocked_cap.starts_with("cap_") && unlocked_cap != pw_token,
        "unlocked cap cookie must be a server-minted cap_ grant, not raw sl_ token"
    );

    // Second redemption attempt must hit max_uses = 1 -> 410 SHARE_LINK_EXHAUSTED!
    let exhausted = http_req(addr, "GET", &format!("/s/{pw_token}"), None, None).await;
    assert_eq!(exhausted.status, 410);
    assert_eq!(exhausted.json()["error"]["code"], "SHARE_LINK_EXHAUSTED");

    // Replaying raw `sl_...` in cap cookie after max_uses=1 exhaustion is also rejected with 401.
    {
        let mut forged_exhausted_jar = CookieJar::default();
        forged_exhausted_jar
            .cookies
            .insert(format!("__Host-paraph_cap_{doc_id}"), pw_token.clone());
        assert_eq!(
            http_req(
                addr,
                "GET",
                &format!("/api/v1/docs/{doc_id}"),
                Some(&mut forged_exhausted_jar),
                None,
            )
            .await
            .status,
            401,
            "raw sl_ token in cap cookie must be rejected even after max_uses=1 redemption"
        );
    }

    // 10. Major 6: Short-lived Share Link Expiry -> PASSIVE View peer receives proactive
    //     ERR_ACCESS_REVOKED + Close(4401) WITHOUT sending any inbound frame!
    let exp_link_res = http_req(
        addr,
        "POST",
        &format!("/api/v1/docs/{doc_id}/share-links"),
        Some(&mut alice_jar),
        Some(&json!({
            "label": "1s Expiring Link",
            "role": "view",
            "expiresInSecs": 1
        })),
    )
    .await;
    assert_eq!(exp_link_res.status, 201);
    let exp_token = exp_link_res.json()["data"]["rawToken"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut exp_jar = CookieJar::default();
    let exp_redeem = http_req(
        addr,
        "GET",
        &format!("/s/{exp_token}"),
        Some(&mut exp_jar),
        None,
    )
    .await;
    assert_eq!(exp_redeem.status, 303);
    let (mut exp_ws, exp_auth, _exp_doc) = handshake_ws_auth(addr, &doc_slug, &exp_jar).await;
    assert_eq!(exp_auth.role, Role::View);

    // Do NOT send any frame: server timer must proactively push ERR_ACCESS_REVOKED + Close(4401)!
    let mut saw_exp_revoked = false;
    loop {
        match exp_ws.recv_next().await {
            WsFrame::Binary(f) if f[0] == MSG_AUTH_STATUS => {
                let p: AuthStatusPayload = serde_json::from_slice(&f[2..]).unwrap();
                if p.error_code.as_deref() == Some("ERR_ACCESS_REVOKED") {
                    saw_exp_revoked = true;
                }
            }
            WsFrame::Binary(_) => {}
            WsFrame::Close(code) => {
                assert_eq!(
                    code, 4401,
                    "passive expired View peer must be proactively closed with 4401"
                );
                break;
            }
        }
    }
    assert!(
        saw_exp_revoked,
        "passive expired View peer must receive ERR_ACCESS_REVOKED before Close(4401)"
    );

    // Redeeming expired link over HTTP returns 410 SHARE_LINK_EXPIRED.
    let exp_http = http_req(addr, "GET", &format!("/s/{exp_token}"), None, None).await;
    assert_eq!(exp_http.status, 410);
    assert_eq!(exp_http.json()["error"]["code"], "SHARE_LINK_EXPIRED");

    // Major 6 (Part 2): Active authenticated WebSocket receives ERR_ACCESS_REVOKED + Close(4401)
    // immediately when POST /api/v1/auth/logout revokes its session!
    {
        let mut logout_ws_jar = CookieJar::default();
        assert_eq!(
            http_req(
                addr,
                "POST",
                "/api/v1/auth/local/login",
                Some(&mut logout_ws_jar),
                Some(&json!({
                    "email": "admin@example.com",
                    "password": "BreakGlassPass!2026"
                })),
            )
            .await
            .status,
            200
        );
        // Add admin as a view member of Alice's doc so admin can connect WS.
        let admin_me = http_req(
            addr,
            "GET",
            "/api/v1/auth/me",
            Some(&mut logout_ws_jar),
            None,
        )
        .await
        .json();
        let admin_uid: Uuid = admin_me["data"]["user"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            http_req(
                addr,
                "POST",
                &format!("/api/v1/docs/{doc_id}/members"),
                Some(&mut alice_jar),
                Some(&json!({ "userId": admin_uid, "role": "view" })),
            )
            .await
            .status,
            201
        );

        check_room_registration_and_grant_rollback(&hub, &store, doc_id, alice_id, admin_uid).await;

        let cap_name = format!("__Host-paraph_cap_{doc_id}");
        logout_ws_jar
            .cookies
            .insert(cap_name.clone(), unlocked_cap.clone());
        let (mut admin_ws, admin_auth, _admin_doc) =
            handshake_ws_auth(addr, &doc_id.to_string(), &logout_ws_jar).await;
        assert_eq!(admin_auth.role, Role::Comment);

        let mut expiring_jar = pw_guest_jar.clone();
        let expiring_token = generate_session_token();
        store
            .create_session(
                &sha256_bytes(&expiring_token),
                admin_uid,
                None,
                None,
                OffsetDateTime::now_utc() + TimeDuration::seconds(2),
            )
            .await
            .unwrap();
        expiring_jar
            .cookies
            .insert("__Host-paraph_session".to_owned(), expiring_token);
        let (mut expiring_ws, expiry_auth, _) =
            handshake_ws_auth(addr, &doc_id.to_string(), &expiring_jar).await;
        assert_eq!(expiry_auth.actor_key, format!("user:{admin_uid}"));
        assert_eq!(expiry_auth.role, Role::Comment);
        assert_eq!(wait_for_revoked_close(&mut expiring_ws).await, 4401);
        let (mut guest_ws, guest_auth, _) =
            handshake_ws_auth(addr, &doc_id.to_string(), &pw_guest_jar).await;
        assert_ne!(guest_auth.actor_key, expiry_auth.actor_key);
        guest_ws.send_close().await;

        assert_eq!(
            http_req(
                addr,
                "POST",
                "/api/v1/auth/logout",
                Some(&mut logout_ws_jar),
                None,
            )
            .await
            .status,
            200
        );

        assert_eq!(wait_for_revoked_close(&mut admin_ws).await, 4401);
    }

    // Major 10: Sliding session cookie refreshes Set-Cookie Max-Age when last_active_at >= 5 minutes old.
    {
        let alice_session_raw = alice_jar
            .get("__Host-paraph_session")
            .expect("alice session cookie")
            .to_owned();
        let alice_session_hash = Sha256::digest(alice_session_raw.as_bytes()).to_vec();
        backdate_session_last_active(db_url, &alice_session_hash).await;

        let slide_resp = http_req(addr, "GET", "/api/v1/auth/me", Some(&mut alice_jar), None).await;
        assert_eq!(slide_resp.status, 200);
        let set_cookies = slide_resp.set_cookies();
        assert!(
            set_cookies.iter().any(|c| {
                c.starts_with(&format!("__Host-paraph_session={alice_session_raw};"))
                    && c.contains("Max-Age=1209600")
            }),
            "expected refreshed sliding Set-Cookie for __Host-paraph_session, got {set_cookies:?}"
        );
    }

    // Blocker 4: Audit event with spreadsheet formula payload in User-Agent is neutralized in CSV export.
    {
        let formula_link_res = http_req_with_headers(
            addr,
            "POST",
            &format!("/api/v1/docs/{doc_id}/share-links"),
            Some(&mut alice_jar),
            Some(&json!({
                "label": "+FormulaLabel",
                "role": "view"
            })),
            &[(
                "User-Agent",
                "=HYPERLINK(\"http://evil.example\",\"click\")",
            )],
        )
        .await;
        assert_eq!(formula_link_res.status, 201);
    }

    // 11. Audit Log Verification: Per-Doc JSON / JSONL / CSV & Instance Admin Endpoint!
    let doc_audit_json = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}/audit-logs"),
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(doc_audit_json.status, 200);
    let audit_items = doc_audit_json.json()["data"]["items"]
        .as_array()
        .unwrap()
        .clone();
    let actions: Vec<&str> = audit_items
        .iter()
        .filter_map(|i| i["action"].as_str())
        .collect();
    assert!(actions.contains(&"doc.create"), "actions={actions:?}");
    assert!(
        actions.contains(&"share_link.create"),
        "actions={actions:?}"
    );
    assert!(
        actions.contains(&"share_link.redeem"),
        "actions={actions:?}"
    );
    assert!(
        actions.contains(&"share_link.revoke"),
        "actions={actions:?}"
    );
    assert!(
        actions.contains(&"sync.auth_violation"),
        "actions={actions:?}"
    );
    let violations: Vec<&JsonValue> = audit_items
        .iter()
        .filter(|i| i["action"] == "sync.auth_violation")
        .collect();
    assert!(
        violations.len() >= 3,
        "expected >=3 sync.auth_violation entries (view write, suggest 4403, expired 4401), got {}",
        violations.len()
    );
    assert!(
        violations
            .iter()
            .any(|v| v["metadata"]["closeCode"] == json!(4403)),
        "expected 4403 sync.auth_violation in audit_logs"
    );

    // JSONL export
    let doc_jsonl = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}/audit-logs?format=jsonl"),
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(doc_jsonl.status, 200);
    assert!(doc_jsonl
        .header("content-type")
        .unwrap()
        .starts_with("application/x-ndjson"));
    let jsonl_text = doc_jsonl.text();
    let jsonl_lines: Vec<&str> = jsonl_text.lines().collect();
    assert_eq!(jsonl_lines.len(), audit_items.len());
    for line in jsonl_lines {
        let parsed: JsonValue = serde_json::from_str(line).expect("valid JSONL line");
        assert!(parsed["action"].is_string());
    }

    // CSV export
    let doc_csv = http_req(
        addr,
        "GET",
        &format!("/api/v1/docs/{doc_id}/audit-logs?format=csv"),
        Some(&mut alice_jar),
        None,
    )
    .await;
    assert_eq!(doc_csv.status, 200);
    assert!(doc_csv
        .header("content-type")
        .unwrap()
        .starts_with("text/csv"));
    let csv_text = doc_csv.text();
    assert!(csv_text.starts_with(
        "id,occurred_at,actor_user_id,actor_email,actor_display_name,actor_link_id,actor_anon_id,ip_addr,user_agent,doc_id,action,metadata"
    ));
    assert!(csv_text.contains("sync.auth_violation"));
    assert!(
        csv_text.contains("\"'=HYPERLINK(\"\"http://evil.example\"\",\"\"click\"\")\""),
        "expected formula-injected User-Agent to be neutralized in CSV export:\n{csv_text}"
    );
    assert!(
        !csv_text.contains(",\"=HYPERLINK("),
        "raw un-neutralized formula must never appear in CSV export"
    );

    // Admin audit endpoint: non-admin Alice gets 403, local instance admin gets 200 with global auth events!
    assert_eq!(
        http_req(
            addr,
            "GET",
            "/api/v1/admin/audit-logs",
            Some(&mut alice_jar),
            None
        )
        .await
        .status,
        403
    );
    let admin_audit = http_req(
        addr,
        "GET",
        "/api/v1/admin/audit-logs",
        Some(&mut admin_jar),
        None,
    )
    .await;
    assert_eq!(admin_audit.status, 200);
    let admin_items = admin_audit.json()["data"]["items"]
        .as_array()
        .unwrap()
        .clone();
    let admin_actions: Vec<&str> = admin_items
        .iter()
        .filter_map(|i| i["action"].as_str())
        .collect();
    assert!(admin_actions.contains(&"auth.login"));
    assert!(admin_actions.contains(&"auth.login_failed"));
    assert!(admin_actions.contains(&"auth.logout"));
    assert!(admin_actions.contains(&"sync.auth_violation"));

    // 12. Blocker 3: Spoofed X-Forwarded-For MUST be ignored on untrusted peers (default trusted_proxies=[]),
    //     so rotating X-Forwarded-For still hits the TCP peer IP rate limit (429 RATE_LIMITED)!
    let mut hit_429 = false;
    for i in 0..12 {
        let spoofed_ip = format!("198.51.100.{}", i + 1);
        let r = http_req_with_headers(
            addr,
            "POST",
            "/api/v1/auth/local/login",
            None,
            Some(&json!({
                "email": format!("ratelimit-target-{i}@example.com"),
                "password": "nope"
            })),
            &[("X-Forwarded-For", &spoofed_ip)],
        )
        .await;
        if r.status == 429 {
            assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
            hit_429 = true;
            break;
        }
        assert_eq!(r.status, 401);
    }
    assert!(
        hit_429,
        "spoofed X-Forwarded-For on untrusted peer must NOT bypass IP rate limit"
    );

    // 13. Blocker 3 (Part 2): Behind a configured trusted proxy (`127.0.0.1/32`), distinct client IPs
    //     targeting the SAME email (local_login) or SAME link (share_link_unlock) hit secondary buckets!
    {
        let mut proxy_cfg = cfg.clone();
        proxy_cfg.server.trusted_proxies = vec!["127.0.0.1/32".to_owned()];
        let (proxy_app, proxy_hub) = build_app(proxy_cfg, store.clone());
        let pl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p_addr = pl.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                pl,
                proxy_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        // Secondary per-email rate limit across distinct X-Forwarded-For client IPs.
        let mut hit_email_429 = false;
        for i in 0..12 {
            let client_ip = format!("203.0.113.{}", i + 10);
            let r = http_req_with_headers(
                p_addr,
                "POST",
                "/api/v1/auth/local/login",
                None,
                Some(&json!({
                    "email": if i % 2 == 0 {
                        " DISTRIBUTED-VICTIM@example.com "
                    } else {
                        "distributed-victim@example.com"
                    },
                    "password": "wrong"
                })),
                &[("X-Forwarded-For", &client_ip)],
            )
            .await;
            if r.status == 429 {
                assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
                hit_email_429 = true;
                break;
            }
            assert_eq!(r.status, 401);
        }
        assert!(
            hit_email_429,
            "distributed login attempts for same email must trigger secondary per-email 429"
        );

        // Secondary per-link rate limit on share-link unlock across distinct X-Forwarded-For IPs.
        let rl_link_res = http_req(
            p_addr,
            "POST",
            &format!("/api/v1/docs/{doc_id}/share-links"),
            Some(&mut alice_jar),
            Some(&json!({
                "label": "Distributed Brute Link",
                "role": "view",
                "password": "SuperSecretLinkPassword!"
            })),
        )
        .await;
        assert_eq!(rl_link_res.status, 201);
        let rl_link_token = rl_link_res.json()["data"]["rawToken"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut rl_pending_jar = CookieJar::default();
        rl_pending_jar
            .cookies
            .insert("__Host-paraph_pending_link".to_owned(), rl_link_token);

        let mut hit_link_429 = false;
        for i in 0..12 {
            let client_ip = format!("198.51.100.{}", i + 50);
            let r = http_req_with_headers(
                p_addr,
                "POST",
                "/api/v1/share-links/unlock",
                Some(&mut rl_pending_jar),
                Some(&json!({ "password": "wrong-password" })),
                &[("X-Forwarded-For", &client_ip)],
            )
            .await;
            if r.status == 429 {
                assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
                hit_link_429 = true;
                break;
            }
            assert_eq!(r.status, 403);
        }
        assert!(
            hit_link_429,
            "distributed password unlock attempts for same link must trigger secondary per-link 429"
        );

        proxy_hub.shutdown_all().await;
    }

    // 14. Minor 14 & Minor 16: Trashed document WS oracle protection (401 for unauth, 410 for owner)
    //     and ACL/share-link mutations rejected with 410 DOC_TRASHED!
    {
        let trash_doc_res = http_req(
            addr,
            "POST",
            "/api/v1/docs",
            Some(&mut alice_jar),
            Some(&json!({ "title": "To Be Trashed" })),
        )
        .await;
        assert_eq!(trash_doc_res.status, 201);
        let trashed_doc_id: Uuid = trash_doc_res.json()["data"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let initial_link = http_req(
            addr,
            "POST",
            &format!("/api/v1/docs/{trashed_doc_id}/share-links"),
            Some(&mut alice_jar),
            Some(&json!({ "label": "Before trash", "role": "view" })),
        )
        .await;
        assert_eq!(initial_link.status, 201);
        let initial_link_id = initial_link.json()["data"]["link"]["id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap();
        assert_eq!(
            http_req(
                addr,
                "DELETE",
                &format!("/api/v1/docs/{trashed_doc_id}"),
                Some(&mut alice_jar),
                None,
            )
            .await
            .status,
            200
        );

        // Unauthenticated WS request on trashed doc MUST return 401 (never 410 oracle!).
        assert!(
            matches!(
                RawWsClient::connect(addr, &format!("/api/v1/docs/{trashed_doc_id}/ws"), None)
                    .await,
                Err(401)
            ),
            "unauthenticated WS probe on trashed doc must return 401, not 410"
        );
        // Authenticated owner WS request on trashed doc returns 410.
        assert!(
            matches!(
                RawWsClient::connect(
                    addr,
                    &format!("/api/v1/docs/{trashed_doc_id}/ws"),
                    Some(&alice_jar)
                )
                .await,
                Err(410)
            ),
            "owner WS connect on trashed doc must return 410"
        );

        // ACL and share-link mutations on trashed doc must return 410 DOC_TRASHED.
        let trashed_add_member = http_req(
            addr,
            "POST",
            &format!("/api/v1/docs/{trashed_doc_id}/members"),
            Some(&mut alice_jar),
            Some(&json!({ "userId": bob_id, "role": "view" })),
        )
        .await;
        assert_eq!(trashed_add_member.status, 410);
        assert_eq!(trashed_add_member.json()["error"]["code"], "DOC_TRASHED");

        let trashed_create_link = http_req(
            addr,
            "POST",
            &format!("/api/v1/docs/{trashed_doc_id}/share-links"),
            Some(&mut alice_jar),
            Some(&json!({ "label": "Blocked", "role": "view" })),
        )
        .await;
        assert_eq!(trashed_create_link.status, 410);
        assert_eq!(trashed_create_link.json()["error"]["code"], "DOC_TRASHED");
        let trashed_revoke_link = http_req(
            addr,
            "DELETE",
            &format!("/api/v1/docs/{trashed_doc_id}/share-links/{initial_link_id}"),
            Some(&mut alice_jar),
            None,
        )
        .await;
        assert_eq!(trashed_revoke_link.status, 410);
        assert_eq!(trashed_revoke_link.json()["error"]["code"], "DOC_TRASHED");
        assert!(matches!(
            store
                .revoke_share_link(trashed_doc_id, initial_link_id)
                .await,
            Err(ServerError::DocTrashed(_))
        ));
        assert!(store
            .lookup_share_link_by_id(initial_link_id)
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_none());
    }

    hub.shutdown_all().await;
}

async fn wait_for_revoked_close(ws: &mut RawWsClient) -> u16 {
    let mut saw_revoked = false;
    loop {
        match ws.recv_next().await {
            WsFrame::Binary(frame) if frame[0] == MSG_AUTH_STATUS => {
                let status: AuthStatusPayload = serde_json::from_slice(&frame[2..]).unwrap();
                saw_revoked |= status.error_code.as_deref() == Some("ERR_ACCESS_REVOKED");
            }
            WsFrame::Binary(_) => {}
            WsFrame::Close(code) => {
                assert!(
                    saw_revoked,
                    "expected access-revoked status before WebSocket close"
                );
                return code;
            }
        }
    }
}

async fn check_room_registration_and_grant_rollback(
    hub: &RoomHub,
    store: &DbStore,
    doc_id: Uuid,
    owner_id: Uuid,
    member_id: Uuid,
) {
    let session_hash = sha256_bytes(&generate_session_token());
    let expires_at = OffsetDateTime::now_utc() + TimeDuration::hours(1);
    store
        .create_session(&session_hash, member_id, None, None, expires_at)
        .await
        .unwrap();
    let identity = PeerIdentity {
        user_id: Some(member_id),
        session_token_hash: Some(session_hash.clone()),
        session_expires_at: Some(expires_at),
        actor_key: format!("user:{member_id}"),
        display_name: "Local admin".to_owned(),
        avatar_url: None,
        color_index: 0,
        role: Role::View,
        ip_addr: None,
        user_agent: None,
        link_id: None,
        grant_token_hash: None,
        link_expires_at: None,
        anon_id: None,
        dev_open_access: false,
    };

    // The HTTP handshake resolved View access while this session and membership were active.
    // Remove each credential before the room consumes Join to exercise that handoff directly.
    assert!(store.remove_doc_member(doc_id, member_id).await.unwrap());
    assert!(matches!(
        hub.join_room(doc_id, identity.clone()).await,
        Err(ServerError::Unauthorized { .. })
    ));
    store
        .upsert_doc_member(doc_id, member_id, Role::View, owner_id)
        .await
        .unwrap();
    assert!(store.revoke_session(&session_hash).await.unwrap());
    assert!(matches!(
        hub.join_room(doc_id, identity.clone()).await,
        Err(ServerError::Unauthorized { .. })
    ));

    let link = store
        .create_share_link(CreateShareLinkInput {
            doc_id,
            label: "Room join and rollback regression".to_owned(),
            token_hash: sha256_bytes(&generate_session_token()),
            role: Role::View,
            require_login: false,
            password_hash: None,
            expires_at: None,
            max_uses: Some(2),
            created_by: owner_id,
        })
        .await
        .unwrap();
    let grant_hash = sha256_bytes(&generate_cap_grant_token());
    assert!(store
        .redeem_share_link_and_mint_grant(link.id, &grant_hash, "guest", 1)
        .await
        .unwrap()
        .is_some());
    assert!(matches!(
        store
            .redeem_share_link_and_mint_grant(link.id, &grant_hash, "guest", 1)
            .await,
        Err(ServerError::DbQuery { .. })
    ));
    assert_eq!(
        store
            .lookup_share_link_by_id(link.id)
            .await
            .unwrap()
            .unwrap()
            .use_count,
        1
    );
    assert!(
        store
            .redeem_share_link_and_mint_grant(
                link.id,
                &sha256_bytes(&generate_cap_grant_token()),
                "other-guest",
                1,
            )
            .await
            .unwrap()
            .is_some(),
        "the failed grant insert must leave the last use available"
    );

    let guest_identity = PeerIdentity {
        user_id: None,
        session_token_hash: None,
        session_expires_at: None,
        actor_key: "guest:test".to_owned(),
        display_name: "Guest".to_owned(),
        link_id: Some(link.id),
        grant_token_hash: Some(grant_hash),
        anon_id: Some("guest".to_owned()),
        ..identity
    };
    assert!(store.revoke_share_link(doc_id, link.id).await.unwrap());
    assert!(matches!(
        hub.join_room(doc_id, guest_identity).await,
        Err(ServerError::Unauthorized { .. })
    ));
}

async fn backdate_session_last_active(db_url: &str, token_hash: &[u8]) {
    let ten_mins_ago = time::OffsetDateTime::now_utc() - time::Duration::minutes(10);
    if db_url.starts_with("sqlite:") {
        let pool = sqlx::SqlitePool::connect(db_url)
            .await
            .expect("connect sqlite for session backdate");
        let ts = ten_mins_ago
            .format(&time::format_description::well_known::Rfc3339)
            .expect("format rfc3339");
        let res = sqlx::query("UPDATE sessions SET last_active_at = ?1 WHERE token_hash = ?2")
            .bind(&ts)
            .bind(token_hash)
            .execute(&pool)
            .await
            .expect("backdate sqlite session");
        assert_eq!(
            res.rows_affected(),
            1,
            "expected 1 sqlite session backdated"
        );
        pool.close().await;
    } else {
        let pool = sqlx::PgPool::connect(db_url)
            .await
            .expect("connect postgres for session backdate");
        let res = sqlx::query("UPDATE sessions SET last_active_at = $1 WHERE token_hash = $2")
            .bind(ten_mins_ago)
            .bind(token_hash)
            .execute(&pool)
            .await
            .expect("backdate postgres session");
        assert_eq!(
            res.rows_affected(),
            1,
            "expected 1 postgres session backdated"
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn sqlite_auth_oidc_share_links_acl_and_audit_logs() {
    let sq = EphemeralSqlite::create();
    run_full_auth_and_acl_suite(sq.url(), "sqlite").await;
}

#[tokio::test]
async fn postgres_auth_oidc_share_links_acl_and_audit_logs() {
    let pg = EphemeralPostgres::start();
    run_full_auth_and_acl_suite(pg.url(), "postgres").await;
}
