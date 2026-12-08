use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{auth, error_response, folders, list_docs, teams, AppState, DocScope, ListDocsParams};
use crate::auth::RequestContext;
use crate::store::DEFAULT_LIST_LIMIT;

const HTML: &str = "text/html; charset=utf-8";
const SESSION_BLOCK: &str = r#"<script type="application/json" id="paraph-session">"#;
const HOME_DOCS_BLOCK: &str = r#"<script type="application/json" id="paraph-home-docs">"#;
const HOME_FOLDERS_BLOCK: &str = r#"<script type="application/json" id="paraph-home-folders">"#;
const HOME_TEAMS_BLOCK: &str = r#"<script type="application/json" id="paraph-home-teams">"#;
const MAX_HOME_DATA_BYTES: usize = 64 * 1024;
const HOME_DATA_TIMEOUT: Duration = Duration::from_millis(75);

#[derive(Embed)]
#[folder = "../../web/dist"]
struct WebAssets;

struct Representation {
    bytes: Bytes,
    etag: HeaderValue,
}

struct Asset {
    identity: Representation,
    zstd: Option<Representation>,
    mime: &'static str,
    cache_control: &'static str,
}

struct Assets {
    files: HashMap<String, Asset>,
    document_index: Option<Asset>,
}

static ASSETS: OnceLock<Assets> = OnceLock::new();

fn is_fingerprinted(path: &str) -> bool {
    path.starts_with("assets/")
        && path.rsplit_once('.').is_some_and(|(stem, _)| {
            let name = stem.as_bytes();
            name.len() > 9
                && name[name.len() - 9] == b'-'
                && name[name.len() - 8..]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

impl Asset {
    fn load(path: &str) -> Self {
        let file = WebAssets::get(path).expect("embedded asset must exist");
        let etag = format!(
            "\"{:x}\"",
            sha2::digest::Output::<Sha256>::from(file.metadata.sha256_hash())
        );
        let bytes = match file.data {
            Cow::Borrowed(data) => Bytes::from_static(data),
            Cow::Owned(data) => Bytes::from(data),
        };
        Self::from_bytes(path, bytes, etag.parse().unwrap())
    }

    fn from_bytes(path: &str, bytes: Bytes, etag: HeaderValue) -> Self {
        let mime = content_type_for_path(path);
        let zstd = matches!(
            path.rsplit('.').next(),
            Some("html" | "css" | "js" | "mjs" | "wasm" | "svg" | "json")
        )
        .then(|| zstd::bulk::compress(&bytes, 3).expect("compress embedded web asset"))
        .filter(|encoded| encoded.len() < bytes.len())
        .map(|encoded| Representation {
            etag: format!("\"{:x}\"", Sha256::digest(&encoded))
                .parse()
                .unwrap(),
            bytes: encoded.into(),
        });

        Self {
            identity: Representation { bytes, etag },
            zstd,
            mime,
            cache_control: if is_fingerprinted(path) {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            },
        }
    }
}

pub(super) fn initialize() {
    ASSETS.get_or_init(|| {
        let mut files: HashMap<_, _> = WebAssets::iter()
            .map(|path| {
                let asset = Asset::load(&path);
                (path.into_owned(), asset)
            })
            .collect();
        let document_index = files.remove("document.html");
        Assets {
            files,
            document_index,
        }
    });
}

fn is_api_path(path: &str) -> bool {
    path == "api" || path.starts_with("api/")
}

fn asset_for_path(path: &str) -> Option<&'static Asset> {
    let assets = ASSETS
        .get()
        .expect("asset cache initialized during startup");
    assets.files.get(path).or_else(|| {
        let last = path.rsplit('/').next().unwrap_or(path);
        if last.contains('.') {
            None
        } else if path.starts_with("d/") {
            assets
                .document_index
                .as_ref()
                .or_else(|| assets.files.get("index.html"))
        } else {
            assets.files.get("index.html")
        }
    })
}

pub(super) fn serves_html(path: &str, method: &Method) -> bool {
    let path = path.trim_start_matches('/');
    matches!(*method, Method::GET | Method::HEAD)
        && !is_api_path(path)
        && asset_for_path(path).is_some_and(|asset| asset.mime == HTML)
}

fn accepts_zstd(headers: &HeaderMap) -> bool {
    let mut wildcard = false;
    for item in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|s| s.split(','))
    {
        let mut fields = item.split(';');
        let coding = fields.next().unwrap().trim();
        let enabled = fields.next().is_none_or(|param| {
            param.trim().split_once('=').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("q")
                    && value
                        .trim()
                        .parse::<f32>()
                        .is_ok_and(|q| q > 0.0 && q <= 1.0)
            })
        });
        if coding.eq_ignore_ascii_case("zstd") {
            return enabled;
        }
        if coding == "*" {
            wildcard = enabled;
        }
    }
    wildcard
}

fn json_block(start: &str, value: &impl Serialize) -> String {
    let json = serde_json::to_string(value).expect("serialize embedded API response");
    // Script data is raw HTML text. Escaping '<' prevents any closing tag.
    let json = json.replace('<', "\\u003c");
    format!("{start}{json}</script>")
}

async fn home_blocks(state: &AppState, ctx: &RequestContext) -> String {
    let params = ListDocsParams {
        limit: Some(DEFAULT_LIST_LIMIT),
        scope: Some(DocScope::All),
        ..Default::default()
    };
    let Ok((docs, folders, teams)) = tokio::time::timeout(HOME_DATA_TIMEOUT, async {
        tokio::join!(
            list_docs(state, ctx, params),
            folders::list_folders(state, ctx, None, None),
            teams::list_teams(state, ctx, "", true),
        )
    })
    .await
    else {
        return String::new();
    };

    let mut blocks = String::new();
    for block in [
        docs.ok().map(|data| json_block(HOME_DOCS_BLOCK, &data)),
        folders
            .ok()
            .map(|data| json_block(HOME_FOLDERS_BLOCK, &data)),
        teams.ok().map(|data| json_block(HOME_TEAMS_BLOCK, &data)),
    ]
    .into_iter()
    .flatten()
    {
        if blocks.len() + block.len() <= MAX_HOME_DATA_BYTES {
            blocks.push_str(&block);
        }
    }
    blocks
}

pub(super) async fn serve(
    State(state): State<AppState>,
    ctx: Option<Extension<RequestContext>>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    if is_api_path(path) {
        return error_response(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("unknown API route '{}'", uri.path()),
        );
    }
    let Some(asset) = asset_for_path(path) else {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    };
    if let Some(Extension(ctx)) =
        ctx.filter(|_| asset.mime == HTML && matches!(method, Method::GET | Method::HEAD))
    {
        // Without a session the static page still loads, and the app asks the API itself.
        if let Ok(session) = auth::auth_me(&state, &ctx).await {
            let mut blocks = json_block(SESSION_BLOCK, &session);
            let home_user =
                session.data.user.as_ref().filter(|_| {
                    method == Method::GET && uri.path() == "/" && ctx.api_token.is_none()
                });
            if let Some(user) = home_user {
                let home = home_blocks(&state, &ctx).await;
                if !home.is_empty() {
                    blocks.push_str(&format!(
                        r#"<meta id="paraph-home-user" content="{}">"#,
                        user.id
                    ));
                    blocks.push_str(&home);
                }
            }
            let template =
                std::str::from_utf8(&asset.identity.bytes).expect("embedded HTML must be UTF-8");
            blocks.push_str("</head>");
            let html = template.replacen("</head>", &blocks, 1);
            let mut response = if accepts_zstd(&headers) {
                let body = zstd::bulk::compress(html.as_bytes(), 3).expect("compress HTML");
                (
                    [
                        (header::CONTENT_TYPE, HTML),
                        (header::CONTENT_ENCODING, "zstd"),
                    ],
                    body,
                )
                    .into_response()
            } else {
                ([(header::CONTENT_TYPE, HTML)], html).into_response()
            };
            let out = response.headers_mut();
            out.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store, private"),
            );
            out.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            return response;
        }
    }
    let compressed = asset.zstd.as_ref().filter(|_| accepts_zstd(&headers));
    let rep = compressed.unwrap_or(&asset.identity);
    let matches = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|s| s == "*" || s.strip_prefix("W/").unwrap_or(s).as_bytes() == rep.etag.as_bytes());
    let mut response = if matches {
        if method == Method::GET || method == Method::HEAD {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            StatusCode::PRECONDITION_FAILED.into_response()
        }
    } else {
        ([(header::CONTENT_TYPE, asset.mime)], rep.bytes.clone()).into_response()
    };
    let out = response.headers_mut();
    out.insert(header::ETAG, rep.etag.clone());
    out.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(asset.cache_control),
    );
    if !matches && compressed.is_some() {
        out.insert(header::CONTENT_ENCODING, HeaderValue::from_static("zstd"));
    }
    response
}

fn content_type_for_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "html" => HTML,
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json; charset=utf-8",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::cookies::CookiePolicy;
    use crate::auth::tokens::{generate_session_token, sha256_bytes};
    use crate::store::teams::{TeamChange, TeamInput};
    use crate::store::{CreateDocInput, DEFAULT_OWNER_ID};
    use crate::{build_app, Config, DbStore};
    use openidconnect::reqwest::Client;
    use serde_json::Value;
    use time::{Duration, OffsetDateTime};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    async fn test_server(store: DbStore) -> String {
        test_server_with_config(store, Config::default()).await
    }

    async fn test_server_with_config(store: DbStore, config: Config) -> String {
        let (app, _) = build_app(config, store);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn session_cookie(store: &DbStore, user: Uuid) -> String {
        let token = generate_session_token();
        store
            .create_session(
                &sha256_bytes(&token),
                user,
                None,
                None,
                OffsetDateTime::now_utc() + Duration::hours(1),
            )
            .await
            .unwrap();
        let cookies = CookiePolicy::from_public_url(&Config::default().app.public_url);
        format!("{}={token}", cookies.session_cookie_name())
    }

    #[test]
    fn public_fonts_always_revalidate() {
        assert!(!is_fingerprinted("fonts/inter-variable.woff2"));
    }

    #[tokio::test]
    async fn negotiated_representations_and_conditional_requests() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let js = WebAssets::iter()
            .find(|path| path.starts_with("assets/index-") && path.ends_with(".js"))
            .unwrap();
        let url = format!("{}/{js}", test_server(store).await);
        let client = Client::new();
        let identity = client
            .get(&url)
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .unwrap();
        assert_eq!(identity.status(), StatusCode::OK);
        assert!(!identity.headers().contains_key(header::CONTENT_ENCODING));
        let identity_tag = identity.headers()[header::ETAG].clone();
        let js = identity.bytes().await.unwrap();
        assert!(!js.is_empty());
        for encoding in ["zstd;q=0", "zstd;q=0, *"] {
            let res = client
                .get(&url)
                .header(header::ACCEPT_ENCODING, encoding)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert!(!res.headers().contains_key(header::CONTENT_ENCODING));
            assert_eq!(res.headers()[header::ETAG], identity_tag);
            assert_eq!(res.bytes().await.unwrap(), js);
        }

        let compressed = client
            .get(&url)
            .header(header::ACCEPT_ENCODING, "zstd")
            .header(header::IF_NONE_MATCH, identity_tag)
            .send()
            .await
            .unwrap();
        assert_eq!(compressed.status(), StatusCode::OK);
        assert_eq!(compressed.headers()[header::CONTENT_ENCODING], "zstd");
        let tag = compressed.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            zstd::bulk::decompress(&compressed.bytes().await.unwrap(), js.len()).unwrap(),
            js.as_ref()
        );

        let weak = format!("W/{tag}");
        for (method, validator, status) in [
            (Method::GET, tag.as_str(), StatusCode::NOT_MODIFIED),
            (Method::GET, &weak, StatusCode::NOT_MODIFIED),
            (Method::GET, "*", StatusCode::NOT_MODIFIED),
            (Method::HEAD, &tag, StatusCode::NOT_MODIFIED),
            (Method::POST, &tag, StatusCode::PRECONDITION_FAILED),
        ] {
            let res = client
                .request(method, &url)
                .header(header::ACCEPT_ENCODING, "zstd")
                .header(header::IF_NONE_MATCH, validator)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), status);
            let headers = res.headers();
            assert_eq!(headers[header::ETAG], tag);
            assert_eq!(
                headers[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
            assert_eq!(headers[header::VARY], "Accept-Encoding");
            assert!(!headers.contains_key(header::CONTENT_ENCODING));
            assert_security_headers(headers);
            assert!(res.bytes().await.unwrap().is_empty());
        }
    }

    fn assert_security_headers(headers: &HeaderMap) {
        assert!(headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'self'"));
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[tokio::test]
    async fn asset_cache_policies_and_fallbacks() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let base = test_server(store).await;
        let client = Client::new();
        let js = WebAssets::iter()
            .find(|p| p.starts_with("assets/") && p.ends_with(".js"))
            .unwrap();
        let font = WebAssets::iter()
            .find(|p| p.starts_with("fonts/") && p.ends_with(".woff2"))
            .unwrap();
        for (path, policy) in [
            (&font, "no-cache"),
            (&js, "public, max-age=31536000, immutable"),
        ] {
            let res = client.get(format!("{base}/{path}")).send().await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers()[header::CACHE_CONTROL], policy, "{path}");
            assert!(res.headers().contains_key(header::ETAG));
            assert_security_headers(res.headers());
        }
        for path in ["missing.js", "api/unknown"] {
            let res = client.get(format!("{base}/{path}")).send().await.unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
            assert_security_headers(res.headers());
            if path == "api/unknown" {
                assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&res.bytes().await.unwrap())
                        .unwrap()["error"]["code"],
                    "NOT_FOUND"
                );
            }
        }
    }

    #[tokio::test]
    async fn html_embeds_auth_me_without_caching_or_script_breakouts() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let display_name = "</script><script>alert(1)</script>";
        let user = store
            .upsert_oidc_user(
                "issuer",
                "subject",
                "user@example.org",
                display_name,
                None,
                1,
            )
            .await
            .unwrap();
        let cookie = session_cookie(&store, user.id).await;
        let base = test_server(store).await;
        let client = Client::new();

        for (cookie, signed_in) in [("", false), (cookie.as_str(), true)] {
            let me = client
                .get(format!("{base}/api/v1/auth/me"))
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            let me: Value = serde_json::from_slice(&me.bytes().await.unwrap()).unwrap();
            assert_eq!(me["data"]["authenticated"], signed_in);
            if signed_in {
                assert_eq!(me["data"]["user"]["displayName"], display_name);
            }

            for path in ["/", "/d/example", "/index.html"] {
                let response = client
                    .get(format!("{base}{path}"))
                    .header(header::COOKIE, cookie)
                    .header(header::IF_NONE_MATCH, "*")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    response.headers()[header::CACHE_CONTROL],
                    "no-store, private"
                );
                assert!(!response.headers().contains_key(header::ETAG));
                assert_security_headers(response.headers());
                let html = response.text().await.unwrap();
                assert!(!html.contains("<script>alert(1)</script>"));
                let (_, block) = html.split_once(SESSION_BLOCK).unwrap();
                let (json, _) = block.split_once("</script>").unwrap();
                let session: Value = serde_json::from_str(json).unwrap();
                assert_eq!(session, me);
            }
        }
    }

    #[tokio::test]
    async fn personalised_html_compresses_and_answers_head() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let user = store
            .upsert_oidc_user("issuer", "zstd", "zstd@example.org", "Zstd", None, 1)
            .await
            .unwrap();
        let cookie = session_cookie(&store, user.id).await;
        let base = test_server(store).await;
        let client = Client::new();

        let compressed = client
            .get(format!("{base}/d/example"))
            .header(header::COOKIE, &cookie)
            .header(header::ACCEPT_ENCODING, "zstd")
            .send()
            .await
            .unwrap();
        assert_eq!(compressed.status(), StatusCode::OK);
        assert_eq!(compressed.headers()[header::CONTENT_ENCODING], "zstd");
        assert_eq!(compressed.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(
            compressed.headers()[header::CACHE_CONTROL],
            "no-store, private"
        );
        let body = zstd::stream::decode_all(&compressed.bytes().await.unwrap()[..]).unwrap();
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains(SESSION_BLOCK) && html.contains("Zstd"));

        let head = client
            .head(format!("{base}/d/example"))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()[header::CACHE_CONTROL], "no-store, private");
        assert!(!head.headers().contains_key(header::ETAG));
        assert!(head.bytes().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn html_falls_back_to_the_static_page_when_the_database_fails() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let user = store
            .upsert_oidc_user("issuer", "down", "down@example.org", "Down", None, 1)
            .await
            .unwrap();
        let cookie = session_cookie(&store, user.id).await;
        let base = test_server(store.clone()).await;
        store.close().await;

        let response = Client::new()
            .get(format!("{base}/d/example"))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], HTML);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        let html = response.text().await.unwrap();
        assert!(html.contains("</head>") && !html.contains(SESSION_BLOCK));
    }

    #[tokio::test]
    async fn home_embeds_only_the_callers_first_page() {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let user = store
            .upsert_oidc_user("issuer", "home", "home@example.org", "Home", None, 1)
            .await
            .unwrap();
        let breakout = "</script><script>alert(1)</script>";
        store
            .insert_folder(breakout, None, user.id, None)
            .await
            .unwrap();
        let team = store
            .save_team(
                DEFAULT_OWNER_ID,
                None,
                TeamInput {
                    name: Some("Operations".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .change_membership(team, TeamChange::Add(user.id, "member"))
            .await
            .unwrap();
        for (owner, slug, title) in [
            (user.id, "own-doc", breakout),
            (DEFAULT_OWNER_ID, "private-doc", "Another user's document"),
        ] {
            store
                .create_doc(CreateDocInput {
                    owner_id: Some(owner),
                    slug: Some(slug.into()),
                    title: Some(title.into()),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let cookie = session_cookie(&store, user.id).await;
        let base = test_server(store.clone()).await;
        let client = Client::new();
        let blocks = [
            (HOME_DOCS_BLOCK, "/api/v1/docs?limit=50&scope=all"),
            (HOME_FOLDERS_BLOCK, "/api/v1/folders"),
            (HOME_TEAMS_BLOCK, "/api/v1/teams?scope=mine"),
        ];

        for (path, cookie) in [
            ("/", ""),
            ("/d/own-doc", cookie.as_str()),
            ("/login", &cookie),
        ] {
            let html = client
                .get(format!("{base}{path}"))
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap();
            for (block, _) in blocks {
                assert!(!html.contains(block), "unexpected home data on {path}");
            }
        }

        let mut dev_config = Config::default();
        dev_config.auth.dev_open_access = true;
        let dev_base = test_server_with_config(store, dev_config).await;
        for (base, cookie, user_id, expected_items) in [
            (base, cookie.as_str(), user.id, [1, 1, 1]),
            (dev_base, "", DEFAULT_OWNER_ID, [2, 0, 0]),
        ] {
            let home = client
                .get(format!("{base}/"))
                .header(header::COOKIE, cookie)
                .header(header::IF_NONE_MATCH, "*")
                .send()
                .await
                .unwrap();
            assert_eq!(home.status(), StatusCode::OK);
            assert_eq!(home.headers()[header::CACHE_CONTROL], "no-store, private");
            assert!(!home.headers().contains_key(header::ETAG));
            let html = home.text().await.unwrap();
            assert!(!html.contains("<script>alert(1)</script>"));
            assert!(html.contains(r"\u003c/script>"));
            assert!(html.contains(&format!(
                r#"<meta id="paraph-home-user" content="{user_id}">"#
            )));

            for ((block, path), expected) in blocks.into_iter().zip(expected_items) {
                let (_, embedded) = html.split_once(block).unwrap();
                let (json, _) = embedded.split_once("</script>").unwrap();
                let embedded: Value = serde_json::from_str(json).unwrap();
                let response = client
                    .get(format!("{base}{path}"))
                    .header(header::COOKIE, cookie)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap();
                let api: Value = serde_json::from_slice(&response).unwrap();
                assert_eq!(embedded, api, "{path}");
                assert_eq!(
                    embedded["data"]["items"].as_array().unwrap().len(),
                    expected
                );
            }
        }
    }
}
