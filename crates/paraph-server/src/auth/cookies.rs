use std::net::IpAddr;

use axum::http::{header, HeaderMap, HeaderValue};
use uuid::Uuid;

/// Cookie naming & security attribute policy derived from `app.public_url`.
///
/// Uses `__Host-paraph_*` + `Secure` whenever `public_url` starts with `https://` OR points to
/// a loopback host (`127.0.0.1`, `localhost`, `[::1]`). Falls back to non-`__Host-` / non-`Secure`
/// only for non-loopback plain `http://` deployments (logging a startup warning).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CookiePolicy {
    secure_host_prefix: bool,
}

impl CookiePolicy {
    pub fn from_public_url(public_url: &str) -> Self {
        let trimmed = public_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let secure_host_prefix = if lower.starts_with("https://") {
            true
        } else if let Some(rest) = lower.strip_prefix("http://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            // Strip optional userinfo (`user@host`) if present.
            let host_port = authority.rsplit('@').next().unwrap_or(authority);
            is_loopback_host_port(host_port)
        } else {
            false
        };
        Self { secure_host_prefix }
    }

    pub fn is_secure_host_prefix(self) -> bool {
        self.secure_host_prefix
    }

    pub fn session_cookie_name(self) -> &'static str {
        if self.secure_host_prefix {
            "__Host-paraph_session"
        } else {
            "paraph_session"
        }
    }

    pub fn oidc_state_cookie_name(self) -> &'static str {
        if self.secure_host_prefix {
            "__Host-paraph_oidc_state"
        } else {
            "paraph_oidc_state"
        }
    }

    pub fn pending_link_cookie_name(self) -> &'static str {
        if self.secure_host_prefix {
            "__Host-paraph_pending_link"
        } else {
            "paraph_pending_link"
        }
    }

    pub fn cap_cookie_name(self, doc_id: Uuid) -> String {
        if self.secure_host_prefix {
            format!("__Host-paraph_cap_{doc_id}")
        } else {
            format!("paraph_cap_{doc_id}")
        }
    }

    pub fn build_set_cookie(self, name: &str, value: &str, max_age_secs: u64) -> HeaderValue {
        debug_assert!(
            is_safe_cookie_value(name),
            "cookie name must be ASCII token"
        );
        debug_assert!(
            is_safe_cookie_value(value),
            "cookie value must not contain delimiters or control chars"
        );
        let raw = if self.secure_host_prefix {
            format!(
                "{name}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age_secs}"
            )
        } else {
            format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}")
        };
        HeaderValue::from_str(&raw).expect("Set-Cookie header value must be valid ASCII")
    }

    pub fn build_clear_cookie(self, name: &str) -> HeaderValue {
        debug_assert!(
            is_safe_cookie_value(name),
            "cookie name must be ASCII token"
        );
        let raw = if self.secure_host_prefix {
            format!(
                "{name}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
            )
        } else {
            format!(
                "{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
            )
        };
        HeaderValue::from_str(&raw).expect("clear Set-Cookie header value must be valid ASCII")
    }
}

/// Parses all `Cookie` request headers and returns the value of `target_name`, if present.
pub fn get_cookie(headers: &HeaderMap, target_name: &str) -> Option<String> {
    for raw_header in headers.get_all(header::COOKIE) {
        let Ok(header_str) = raw_header.to_str() else {
            continue;
        };
        for pair in header_str.split(';') {
            let trimmed = pair.trim();
            let Some((name, val)) = trimmed.split_once('=') else {
                continue;
            };
            if name.trim() == target_name {
                let unquoted = val
                    .trim()
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or_else(|| val.trim());
                if !unquoted.is_empty() {
                    return Some(unquoted.to_owned());
                }
            }
        }
    }
    None
}

fn is_loopback_host_port(host_port: &str) -> bool {
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        ipv6
    } else if let Some((h, _port)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        h
    } else {
        host_port
    };

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

fn is_safe_cookie_value(s: &str) -> bool {
    s.bytes()
        .all(|b| (0x21..=0x7e).contains(&b) && b != b';' && b != b',' && b != b'"' && b != b'\\')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_policy_uses_host_prefix_for_https_and_loopback() {
        for url in [
            "https://docs.example.com",
            "https://docs.example.com:8443/sub",
            "http://127.0.0.1:8080",
            "http://127.0.0.1",
            "http://localhost:3000",
            "http://[::1]:8080",
        ] {
            let policy = CookiePolicy::from_public_url(url);
            assert!(
                policy.is_secure_host_prefix(),
                "expected __Host- + Secure for '{url}'"
            );
            assert_eq!(policy.session_cookie_name(), "__Host-paraph_session");
            assert_eq!(policy.oidc_state_cookie_name(), "__Host-paraph_oidc_state");
            assert_eq!(
                policy.pending_link_cookie_name(),
                "__Host-paraph_pending_link"
            );
            let doc_id = Uuid::nil();
            assert_eq!(
                policy.cap_cookie_name(doc_id),
                format!("__Host-paraph_cap_{doc_id}")
            );
            let set = policy.build_set_cookie(policy.session_cookie_name(), "abc123", 3600);
            let s = set.to_str().unwrap();
            assert!(s.contains("__Host-paraph_session=abc123"));
            assert!(s.contains("HttpOnly"));
            assert!(s.contains("Secure"));
            assert!(s.contains("SameSite=Lax"));
            assert!(s.contains("Path=/"));
            assert!(s.contains("Max-Age=3600"));
        }
    }

    #[test]
    fn cookie_policy_falls_back_only_for_non_loopback_http() {
        for url in [
            "http://192.168.1.50:8080",
            "http://paraph.lan",
            "http://0.0.0.0:8080",
        ] {
            let policy = CookiePolicy::from_public_url(url);
            assert!(
                !policy.is_secure_host_prefix(),
                "expected non-__Host- fallback for '{url}'"
            );
            assert_eq!(policy.session_cookie_name(), "paraph_session");
            assert_eq!(policy.oidc_state_cookie_name(), "paraph_oidc_state");
            assert_eq!(policy.pending_link_cookie_name(), "paraph_pending_link");
            let doc_id = Uuid::nil();
            assert_eq!(
                policy.cap_cookie_name(doc_id),
                format!("paraph_cap_{doc_id}")
            );
            let set = policy.build_set_cookie(policy.session_cookie_name(), "abc123", 60);
            let s = set.to_str().unwrap();
            assert!(!s.contains("Secure"));
            assert!(s.contains("HttpOnly"));
            assert!(s.contains("SameSite=Lax"));
            assert!(s.contains("Path=/"));
        }
    }

    #[test]
    fn parses_multiple_cookie_headers_and_clear_cookie() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("other=1; __Host-paraph_session=tok_abc_123"),
        );
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("__Host-paraph_pending_link=\"sl_tokenval\""),
        );
        assert_eq!(
            get_cookie(&headers, "__Host-paraph_session").as_deref(),
            Some("tok_abc_123")
        );
        assert_eq!(
            get_cookie(&headers, "__Host-paraph_pending_link").as_deref(),
            Some("sl_tokenval")
        );
        assert_eq!(get_cookie(&headers, "missing"), None);

        let policy = CookiePolicy::from_public_url("https://paraph.example.com");
        let clear = policy.build_clear_cookie("__Host-paraph_session");
        let s = clear.to_str().unwrap();
        assert!(s.contains("Max-Age=0"));
        assert!(s.contains("Secure"));
    }
}
