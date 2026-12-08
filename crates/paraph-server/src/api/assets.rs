use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;
use sha2::{Digest, Sha256};

use super::{error_response, AppState};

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
    session_document_index: Option<Asset>,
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
        let session_document_index = document_index
            .as_ref()
            .or_else(|| files.get("index.html"))
            .map(|asset| {
                let index = std::str::from_utf8(&asset.identity.bytes)
                    .expect("embedded index must be UTF-8")
                    .replacen("</head>", "<meta name=\"paraph-session-auth\"></head>", 1);
                let etag = format!("\"{:x}\"", Sha256::digest(index.as_bytes()));
                Asset::from_bytes("document.html", index.into(), etag.parse().unwrap())
            });
        Assets {
            files,
            document_index,
            session_document_index,
        }
    });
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

pub(super) async fn serve(
    State(state): State<AppState>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return error_response(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("unknown API route '{}'", uri.path()),
        );
    }
    let assets = ASSETS
        .get()
        .expect("asset cache initialized during startup");
    let asset = assets.files.get(path).or_else(|| {
        let last = path.rsplit('/').next().unwrap_or(path);
        if last.contains('.') {
            None
        } else if path.starts_with("d/") {
            let index = if state.config.auth.dev_open_access {
                &assets.document_index
            } else {
                &assets.session_document_index
            };
            index.as_ref().or_else(|| assets.files.get("index.html"))
        } else {
            assets.files.get("index.html")
        }
    });
    let Some(asset) = asset else {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    };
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
        "html" => "text/html; charset=utf-8",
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
    use crate::{build_app, Config, DbStore};
    use openidconnect::reqwest::Client;
    use tokio::net::TcpListener;

    async fn test_server() -> String {
        let store = DbStore::connect("sqlite::memory:").await.unwrap();
        let (app, _) = build_app(Config::default(), store);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[test]
    fn public_fonts_always_revalidate() {
        assert!(!is_fingerprinted("fonts/inter-variable.woff2"));
    }

    #[tokio::test]
    async fn negotiated_representations_and_conditional_requests() {
        let url = test_server().await + "/";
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
        let html = identity.bytes().await.unwrap();
        assert!(!html.is_empty());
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
            assert_eq!(res.bytes().await.unwrap(), html);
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
            zstd::bulk::decompress(&compressed.bytes().await.unwrap(), html.len()).unwrap(),
            html.as_ref()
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
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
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
        let base = test_server().await;
        let client = Client::new();
        let js = WebAssets::iter()
            .find(|p| p.starts_with("assets/") && p.ends_with(".js"))
            .unwrap();
        let font = WebAssets::iter()
            .find(|p| p.starts_with("fonts/") && p.ends_with(".woff2"))
            .unwrap();
        for (path, policy) in [
            ("", "no-cache"),
            ("d/example", "no-cache"),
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
}
