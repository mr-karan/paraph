pub mod cookies;
pub mod oidc;
pub mod rate_limit;
pub mod tokens;

use std::net::{IpAddr, SocketAddr};

use axum::http::{header, HeaderMap};
use paraph_core::Role;
use time::OffsetDateTime;
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::cookies::{get_cookie, CookiePolicy};
use crate::auth::tokens::{
    deterministic_color_index, hash_password_async, is_valid_cap_grant_token, sha256_bytes,
};
use crate::config::{normalize_ip, Config, IpCidr};
use crate::error::ServerError;
use crate::store::{min_opt_time, DbStore, DocRecord, UserRecord, DEFAULT_OWNER_ID};

use crate::store::tokens::AuthenticatedApiToken;

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub(crate) capability_only: bool,
    pub api_token: Option<AuthenticatedApiToken>,
    pub session_user: Option<UserRecord>,
    pub session_token_hash: Option<Vec<u8>>,
    pub raw_session_token: Option<String>,
    pub session_slid: bool,
    pub session_expires_at: Option<OffsetDateTime>,
    pub ip_addr: Option<String>,
    pub user_agent: Option<String>,
}

pub(crate) fn token_actor_key(
    owner: impl std::fmt::Display,
    token: impl std::fmt::Display,
) -> String {
    format!("user:{owner}/token:{token}")
}

// Match the editor's authorSlotFromId for a token that has no live presence.
pub(crate) fn token_color_index(key: &str) -> i16 {
    let hash = key.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    (hash % 8) as i16
}

pub(crate) fn actor_token_id(key: &str) -> Option<Uuid> {
    key.strip_prefix("user:")?
        .split_once("/token:")?
        .1
        .parse()
        .ok()
}

pub(crate) fn user_actor(
    user: &UserRecord,
    token: Option<(Uuid, &str)>,
    role: Role,
) -> paraph_core::VerifiedActor {
    let (actor_key, display_name) = match token {
        Some((id, name)) => (
            token_actor_key(user.id, id),
            format!("{name} · via {}", user.display_name),
        ),
        None => (format!("user:{}", user.id), user.display_name.clone()),
    };
    paraph_core::VerifiedActor {
        actor_key,
        display_name,
        role,
    }
}

impl RequestContext {
    pub(crate) fn token_id(&self) -> Option<Uuid> {
        self.api_token.as_ref().map(|token| token.id)
    }

    pub(crate) fn user_actor(&self, user: &UserRecord, role: Role) -> paraph_core::VerifiedActor {
        user_actor(
            user,
            self.api_token.as_ref().map(|t| (t.id, t.name.as_str())),
            role,
        )
    }

    pub fn has_oidc_session(&self) -> bool {
        self.session_user
            .as_ref()
            .is_some_and(UserRecord::is_oidc_user)
    }
}

#[derive(Debug, Clone)]
pub struct EffectiveDocAccess {
    pub role: Role,
    pub user: Option<UserRecord>,
    pub link_id: Option<Uuid>,
    pub grant_token_hash: Option<Vec<u8>>,
    pub link_expires_at: Option<OffsetDateTime>,
    pub anon_id: Option<String>,
    pub actor_key: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub color_index: u8,
    pub dev_open_access: bool,
}

/// Extracts request metadata (`ip_addr`, `user_agent`) and resolves any active session cookie.
pub async fn extract_request_context(
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    trusted_proxies: &[IpCidr],
    cookie_policy: CookiePolicy,
    store: &DbStore,
    session_ttl_days: Option<u64>,
) -> Result<RequestContext, ServerError> {
    let ip_addr = extract_client_ip(headers, peer_addr, trusted_proxies);
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(256).collect::<String>());

    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let invalid = || ServerError::Unauthorized {
            code: "INVALID_API_TOKEN",
            message: "invalid or inactive bearer token".into(),
        };
        let (scheme, raw) = value
            .to_str()
            .ok()
            .and_then(|v| v.split_once(' '))
            .ok_or_else(invalid)?;
        if headers.get_all(header::AUTHORIZATION).iter().count() != 1
            || !scheme.eq_ignore_ascii_case("Bearer")
            || !tokens::valid_api_token(raw)
        {
            return Err(invalid());
        }
        let (user_id, token) = store
            .authenticate_token(&sha256_bytes(raw))
            .await?
            .ok_or_else(invalid)?;
        let user = store.get_user_by_id(user_id).await?.ok_or_else(invalid)?;
        return Ok(RequestContext {
            session_user: Some(user),
            session_expires_at: token.expires_at,
            capability_only: false,
            api_token: Some(token),
            session_token_hash: None,
            raw_session_token: None,
            session_slid: false,
            ip_addr,
            user_agent,
        });
    }
    let (session_user, session_token_hash, raw_session_token, session_slid, session_expires_at) =
        if let Some(raw_token) = get_cookie(headers, cookie_policy.session_cookie_name()) {
            let token_hash = sha256_bytes(&raw_token);
            let session = match session_ttl_days {
                Some(days) => store.get_session_user(&token_hash, days).await?,
                None => store.lookup_active_session(&token_hash).await?.map(
                    |(user, session_expires_at)| crate::store::SessionUserRecord {
                        user,
                        session_expires_at,
                        slid: false,
                    },
                ),
            };
            match session {
                Some(session) => (
                    Some(session.user),
                    Some(token_hash),
                    Some(raw_token),
                    session.slid,
                    Some(session.session_expires_at),
                ),
                None => (None, None, None, false, None),
            }
        } else {
            (None, None, None, false, None)
        };

    let capability_only = session_user.is_none()
        && headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(name, value)| {
                name.strip_prefix("__Host-")
                    .unwrap_or(name)
                    .starts_with("paraph_cap_")
                    && is_valid_cap_grant_token(value.trim_matches('"'))
            });

    Ok(RequestContext {
        capability_only,
        api_token: None,
        session_user,
        session_token_hash,
        raw_session_token,
        session_slid,
        session_expires_at,
        ip_addr,
        user_agent,
    })
}

/// Resolves the caller's IP address using the TCP peer socket address, trusting `X-Forwarded-For`
/// or `X-Real-Ip` ONLY when the TCP peer IP is in `trusted_proxies`.
pub fn extract_client_ip(
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    trusted_proxies: &[IpCidr],
) -> Option<String> {
    let peer_ip = peer_addr.map(|sock| normalize_ip(sock.ip()));
    let peer_is_trusted =
        peer_ip.is_some_and(|ip| trusted_proxies.iter().any(|cidr| cidr.contains(ip)));

    if peer_is_trusted {
        // Collect all X-Forwarded-For hops in order and walk right-to-left to find the rightmost
        // valid IP address that is NOT itself a trusted proxy.
        let mut hops: Vec<&str> = Vec::new();
        for raw_hdr in headers.get_all("x-forwarded-for") {
            if let Ok(s) = raw_hdr.to_str() {
                for part in s.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        hops.push(trimmed);
                    }
                }
            }
        }
        if !hops.is_empty() {
            for hop in hops.into_iter().rev() {
                let Ok(parsed_ip) = hop.parse::<IpAddr>() else {
                    break;
                };
                let normalized = normalize_ip(parsed_ip);
                if !trusted_proxies.iter().any(|cidr| cidr.contains(normalized)) {
                    return Some(normalized.to_string());
                }
            }
        }

        if let Some(xri) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(parsed_ip) = xri.parse::<IpAddr>() {
                return Some(normalize_ip(parsed_ip).to_string());
            }
        }
    }

    peer_ip.map(|ip| ip.to_string())
}

#[derive(Clone, Copy)]
pub(crate) enum DocAccessMode {
    ActiveLink,
    CommentMutation,
}

/// Resolves effective document access (`MAX(member_role, valid_grant_role)`) for REST & WS callers.
pub async fn resolve_doc_access(
    headers: &HeaderMap,
    ctx: &RequestContext,
    doc: &DocRecord,
    cookie_policy: CookiePolicy,
    config: &Config,
    store: &DbStore,
) -> Result<Option<EffectiveDocAccess>, ServerError> {
    resolve_doc_access_with_mode(
        headers,
        ctx,
        doc,
        cookie_policy,
        config,
        store,
        DocAccessMode::ActiveLink,
    )
    .await
}

pub(crate) async fn resolve_doc_access_with_mode(
    headers: &HeaderMap,
    ctx: &RequestContext,
    doc: &DocRecord,
    cookie_policy: CookiePolicy,
    config: &Config,
    store: &DbStore,
    mode: DocAccessMode,
) -> Result<Option<EffectiveDocAccess>, ServerError> {
    if let Some(token) = &ctx.api_token {
        token.check_scope(doc, store).await?;
    }
    let member_role = if let Some(user) = &ctx.session_user {
        if doc.owner_id == user.id {
            Some(Role::Owner)
        } else {
            store.get_doc_member_role(doc.id, user.id).await?
        }
    } else {
        None
    };

    struct ValidCapGrant {
        link_id: Uuid,
        grant_hash: Vec<u8>,
        role: Role,
        expires_at: Option<OffsetDateTime>,
        anon_id: String,
        label: String,
    }

    let cap_cookie_name = cookie_policy.cap_cookie_name(doc.id);
    let mut valid_grant: Option<ValidCapGrant> = None;
    if let Some(raw_cookie) =
        get_cookie(headers, &cap_cookie_name).filter(|_| ctx.api_token.is_none())
    {
        // Strictly accept ONLY server-minted capability grant tokens (`cap_...`), never raw `sl_...` tokens.
        if is_valid_cap_grant_token(&raw_cookie) {
            let grant_hash = sha256_bytes(&raw_cookie);
            if let Some(grant) = store.lookup_share_link_grant_by_hash(&grant_hash).await? {
                let now = OffsetDateTime::now_utc();
                let active = grant.doc_id == doc.id
                    // Comment mutations can report 410 to a caller with a valid grant.
                    && (!grant.doc_trashed || matches!(mode, DocAccessMode::CommentMutation))
                    && grant.revoked_at.is_none()
                    && grant.link_expires_at.is_none_or(|exp| now < exp)
                    && grant.grant_expires_at.is_none_or(|exp| now < exp)
                    && (!grant.require_login || ctx.has_oidc_session());
                if active {
                    let effective_exp = min_opt_time(grant.link_expires_at, grant.grant_expires_at);
                    valid_grant = Some(ValidCapGrant {
                        link_id: grant.share_link_id,
                        grant_hash,
                        role: grant.role,
                        expires_at: effective_exp,
                        anon_id: grant.anon_id,
                        label: grant.label,
                    });
                }
            }
        }
    }

    let effective_role = match (member_role, valid_grant.as_ref().map(|g| g.role)) {
        (Some(m), Some(l)) => Some(m.max(l)),
        (Some(m), None) => Some(m),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    };

    if let Some(role) = effective_role {
        let role = ctx
            .api_token
            .as_ref()
            .map_or(role, |token| role.min(token.role_ceiling));
        if let Some(user) = &ctx.session_user {
            let (link_id, grant_token_hash, link_expires_at) = match &valid_grant {
                Some(g) => {
                    let relies_on_link = member_role.is_none_or(|m| g.role > m);
                    (
                        Some(g.link_id),
                        Some(g.grant_hash.clone()),
                        if relies_on_link { g.expires_at } else { None },
                    )
                }
                None => (None, None, None),
            };
            let actor = ctx.user_actor(user, role);
            let color_index = if ctx.api_token.is_some() {
                token_color_index(&actor.actor_key)
            } else {
                user.color_index.rem_euclid(8)
            } as u8;
            return Ok(Some(EffectiveDocAccess {
                role,
                user: Some(user.clone()),
                link_id,
                grant_token_hash,
                link_expires_at,
                anon_id: None,
                actor_key: actor.actor_key,
                display_name: actor.display_name,
                avatar_url: user.avatar_url.clone().filter(|_| ctx.api_token.is_none()),
                color_index,
                dev_open_access: false,
            }));
        }

        if let Some(g) = valid_grant {
            let display_name = if g.label.trim().is_empty() {
                "Guest".to_owned()
            } else {
                format!(
                    "Guest ({})",
                    g.label.trim().chars().take(32).collect::<String>()
                )
            };
            let color_index =
                deterministic_color_index(&format!("link:{}:{}", g.link_id, g.anon_id)) as u8;
            return Ok(Some(EffectiveDocAccess {
                role,
                user: None,
                link_id: Some(g.link_id),
                grant_token_hash: Some(g.grant_hash),
                link_expires_at: g.expires_at,
                anon_id: Some(g.anon_id.clone()),
                actor_key: format!("link:{}:{}", g.link_id, g.anon_id),
                display_name,
                avatar_url: None,
                color_index,
                dev_open_access: false,
            }));
        }
    }

    if config.auth.dev_open_access && ctx.api_token.is_none() {
        let default_user = store.get_user_by_id(DEFAULT_OWNER_ID).await?;
        let display_name = default_user
            .as_ref()
            .map(|u| u.display_name.clone())
            .unwrap_or_else(|| "Workspace Owner".to_owned());
        return Ok(Some(EffectiveDocAccess {
            role: Role::Owner,
            user: default_user,
            link_id: None,
            grant_token_hash: None,
            link_expires_at: None,
            anon_id: None,
            actor_key: format!("user:{DEFAULT_OWNER_ID}"),
            display_name,
            avatar_url: None,
            color_index: 0,
            dev_open_access: true,
        }));
    }

    Ok(None)
}

/// Bootstraps the optional break-glass local admin account on server startup when configured
/// and local authentication is enabled (`!config.auth.disable_local`).
pub async fn bootstrap_local_admin(
    config: &Config,
    store: &DbStore,
) -> Result<Option<UserRecord>, ServerError> {
    if config.auth.disable_local {
        return Ok(None);
    }
    let (Some(email_raw), Some(password)) = (
        config.auth.local_admin_email.as_deref(),
        config.auth.local_admin_password.as_deref(),
    ) else {
        return Ok(None);
    };
    let email = email_raw.trim().to_ascii_lowercase();
    if email.is_empty() || password.is_empty() {
        return Ok(None);
    }

    let password_hash = hash_password_async(password.to_owned()).await?;
    let color_index = deterministic_color_index(&email);
    let display_name = "Instance Admin".to_owned();
    let user = store
        .upsert_local_admin(&email, &display_name, &password_hash, color_index)
        .await?;
    info!(
        user_id = %user.id,
        email = %user.email,
        "bootstrapped break-glass local instance admin"
    );
    Ok(Some(user))
}

/// Emits a clear startup warning if `app.public_url` forces non-`__Host-` / non-`Secure` cookies.
pub fn warn_if_insecure_cookie_policy(config: &Config, policy: CookiePolicy) {
    if !policy.is_secure_host_prefix() {
        warn!(
            public_url = %config.app.public_url,
            "app.public_url is a non-loopback plain HTTP URL; falling back to non-__Host- cookies without the Secure attribute; terminate HTTPS in front of Paraph and set app.public_url to https://..."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn extract_client_ip_ignores_forwarding_headers_from_untrusted_peers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 5.6.7.8"),
        );
        headers.insert("x-real-ip", HeaderValue::from_static("9.9.9.9"));
        let peer: SocketAddr = "203.0.113.10:54321".parse().unwrap();

        // Empty trusted_proxies -> must return peer IP directly.
        assert_eq!(
            extract_client_ip(&headers, Some(peer), &[]),
            Some("203.0.113.10".to_owned())
        );

        // Unrelated trusted proxy CIDR -> still untrusted peer.
        let proxies = vec![IpCidr::parse("10.0.0.0/8").unwrap()];
        assert_eq!(
            extract_client_ip(&headers, Some(peer), &proxies),
            Some("203.0.113.10".to_owned())
        );
    }

    #[test]
    fn extract_client_ip_scans_right_to_left_for_trusted_proxies() {
        let proxies = vec![
            IpCidr::parse("127.0.0.1/32").unwrap(),
            IpCidr::parse("10.0.0.0/8").unwrap(),
        ];
        let peer: SocketAddr = "127.0.0.1:44444".parse().unwrap();

        // Spoofed leftmost IP + real client IP + internal proxy hop -> picks real client IP!
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("198.51.100.99, 203.0.113.42, 10.1.2.3"),
        );
        assert_eq!(
            extract_client_ip(&headers, Some(peer), &proxies),
            Some("203.0.113.42".to_owned())
        );

        // Malformed XFF falls back to valid X-Real-Ip when peer is trusted.
        let mut headers2 = HeaderMap::new();
        headers2.insert("x-forwarded-for", HeaderValue::from_static("garbage-value"));
        headers2.insert("x-real-ip", HeaderValue::from_static("203.0.113.77"));
        assert_eq!(
            extract_client_ip(&headers2, Some(peer), &proxies),
            Some("203.0.113.77".to_owned())
        );

        // Invalid X-Real-Ip falls back to peer IP.
        let mut headers3 = HeaderMap::new();
        headers3.insert("x-real-ip", HeaderValue::from_static("not-an-ip"));
        assert_eq!(
            extract_client_ip(&headers3, Some(peer), &proxies),
            Some("127.0.0.1".to_owned())
        );
    }
}
