use std::sync::OnceLock;

use argon2::password_hash::rand_core::OsRng as ArgonOsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::rngs::OsRng;
use rand::TryRngCore;
use sha2::{Digest, Sha256};

use crate::error::ServerError;

const BASE62_ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const SHARE_LINK_PREFIX: &str = "sl_";
pub const SHARE_LINK_RANDOM_LEN: usize = 32;
pub const SHARE_LINK_TOTAL_LEN: usize = SHARE_LINK_PREFIX.len() + SHARE_LINK_RANDOM_LEN;

/// Server-issued capability grant cookie token (`cap_<44-char-base62>`, ~262 bits entropy).
pub const CAP_GRANT_PREFIX: &str = "cap_";
pub const CAP_GRANT_RANDOM_LEN: usize = 44;
pub const CAP_GRANT_TOTAL_LEN: usize = CAP_GRANT_PREFIX.len() + CAP_GRANT_RANDOM_LEN;

static DUMMY_ARGON2_HASH: OnceLock<String> = OnceLock::new();

fn fill_os_random(buf: &mut [u8]) {
    OsRng
        .try_fill_bytes(buf)
        .expect("OS CSPRNG must be available");
}

/// Generates a 256-bit CSPRNG session token encoded as 64 lowercase hex characters.
pub fn generate_session_token() -> String {
    let mut raw = [0u8; 32];
    fill_os_random(&mut raw);
    hex_encode(&raw)
}

/// Generates a uniform random base62 string of `len` characters using rejection sampling
/// (`byte < 248`, since `248 = 62 * 4`) over the OS CSPRNG.
pub fn generate_random_base62(len: usize) -> String {
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        fill_os_random(&mut buf);
        for &b in &buf {
            if b < 248 {
                out.push(BASE62_ALPHABET[(b % 62) as usize] as char);
                if out.len() == len {
                    break;
                }
            }
        }
    }
    out
}

/// Generates a capability share-link raw token in format `sl_<32-char-base62>` (~190 bits entropy).
pub fn generate_share_link_token() -> String {
    let mut out = String::with_capacity(SHARE_LINK_TOTAL_LEN);
    out.push_str(SHARE_LINK_PREFIX);
    out.push_str(&generate_random_base62(SHARE_LINK_RANDOM_LEN));
    out
}

pub fn is_valid_share_link_token(raw: &str) -> bool {
    if raw.len() != SHARE_LINK_TOTAL_LEN {
        return false;
    }
    let Some(body) = raw.strip_prefix(SHARE_LINK_PREFIX) else {
        return false;
    };
    body.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Generates a 256-bit+ CSPRNG capability grant token (`cap_<44-char-base62>`) for
/// `__Host-paraph_cap_{docId}` cookies after redemption / password unlock.
pub fn generate_cap_grant_token() -> String {
    let mut out = String::with_capacity(CAP_GRANT_TOTAL_LEN);
    out.push_str(CAP_GRANT_PREFIX);
    out.push_str(&generate_random_base62(CAP_GRANT_RANDOM_LEN));
    out
}

pub fn is_valid_cap_grant_token(raw: &str) -> bool {
    if raw.len() != CAP_GRANT_TOTAL_LEN {
        return false;
    }
    let Some(body) = raw.strip_prefix(CAP_GRANT_PREFIX) else {
        return false;
    };
    body.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn sha256_bytes(input: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hasher.finalize().to_vec()
}

pub fn sha256_hex(input: &str) -> String {
    hex_encode(&sha256_bytes(input))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn deterministic_color_index(seed: &str) -> i16 {
    let digest = sha256_bytes(seed);
    i16::from(digest[0] % 8)
}

/// Validates a relative post-login redirect path.
///
/// Must start with a single `'/'`, never contain `'//'` or `'\\'`, consist strictly of printable
/// ASCII bytes (`0x20..=0x7e`), and never contain a URL scheme separator (`"://"`).
pub fn validate_safe_next_path(raw: &str) -> Option<String> {
    if raw
        .bytes()
        .any(|b| !(0x20..=0x7e).contains(&b) || b == b'\\')
    {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if !trimmed.starts_with('/') || trimmed.starts_with("//") || trimmed.contains("//") {
        return None;
    }
    if trimmed.contains("://") {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Constant-time equality comparison for ASCII/byte secrets such as OIDC `state`.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn hash_password_async(password: String) -> Result<String, ServerError> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut ArgonOsRng);
        let argon2 = Argon2::default();
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|err| {
                ServerError::Protocol(format!("Argon2id password hashing failed: {err}"))
            })
    })
    .await
    .map_err(|err| ServerError::Protocol(format!("password hashing worker panicked: {err}")))?
}

pub async fn verify_password_async(
    password: String,
    phc_hash: String,
) -> Result<bool, ServerError> {
    tokio::task::spawn_blocking(move || {
        let Ok(parsed) = PasswordHash::new(&phc_hash) else {
            return Ok(false);
        };
        let argon2 = Argon2::default();
        Ok(argon2.verify_password(password.as_bytes(), &parsed).is_ok())
    })
    .await
    .map_err(|err| ServerError::Protocol(format!("password verification worker panicked: {err}")))?
}

/// Runs a real Argon2id verification against a cached dummy PHC hash so login timing does not
/// reveal whether an email exists or has a local password configured.
pub async fn verify_dummy_password_async(password: String) -> Result<bool, ServerError> {
    tokio::task::spawn_blocking(move || {
        let dummy_phc = DUMMY_ARGON2_HASH.get_or_init(|| {
            let salt = SaltString::generate(&mut ArgonOsRng);
            Argon2::default()
                .hash_password(b"paraph-constant-time-dummy-secret", &salt)
                .expect("dummy Argon2id hash generation must succeed")
                .to_string()
        });
        if let Ok(parsed) = PasswordHash::new(dummy_phc) {
            let _ = Argon2::default().verify_password(password.as_bytes(), &parsed);
        }
        Ok(false)
    })
    .await
    .map_err(|err| {
        ServerError::Protocol(format!(
            "dummy password verification worker panicked: {err}"
        ))
    })?
}

pub(crate) fn valid_api_token(raw: &str) -> bool {
    raw.strip_prefix("paraph_tok_")
        .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
pub(crate) fn generate_api_token() -> String {
    format!("paraph_tok_{}", generate_random_base62(40))
}
pub(crate) fn scope_denied(resource: &str) -> ServerError {
    ServerError::Forbidden {
        code: "TOKEN_SCOPE_DENIED",
        message: format!("{resource} is outside the API token scope"),
    }
}
impl crate::store::tokens::AuthenticatedApiToken {
    pub(crate) async fn check_scope(
        &self,
        doc: &crate::store::DocRecord,
        store: &crate::DbStore,
    ) -> Result<(), ServerError> {
        if self.doc_id.is_some_and(|id| id != doc.id) {
            return Err(scope_denied("document"));
        }
        if let Some(team) = self.team_id {
            if doc.team_id != Some(team) && store.team_grants(doc.id, Some(team)).await?.is_empty()
            {
                return Err(scope_denied("document"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_link_and_session_tokens_have_expected_format_and_uniqueness() {
        let s1 = generate_session_token();
        let s2 = generate_session_token();
        assert_eq!(s1.len(), 64);
        assert_ne!(s1, s2);
        assert!(s1.bytes().all(|b| b.is_ascii_hexdigit()));

        let l1 = generate_share_link_token();
        let l2 = generate_share_link_token();
        assert!(is_valid_share_link_token(&l1));
        assert!(is_valid_share_link_token(&l2));
        assert_ne!(l1, l2);
        assert_eq!(l1.len(), 35);
        assert!(!is_valid_share_link_token("sl_too_short"));
        assert!(!is_valid_share_link_token(
            "bad_01234567890123456789012345678901"
        ));
        assert!(!is_valid_share_link_token(
            "sl_0123456789012345678901234567890!"
        ));

        let g1 = generate_cap_grant_token();
        let g2 = generate_cap_grant_token();
        assert!(is_valid_cap_grant_token(&g1));
        assert!(is_valid_cap_grant_token(&g2));
        assert_ne!(g1, g2);
        assert_eq!(g1.len(), CAP_GRANT_TOTAL_LEN);
        assert!(!is_valid_cap_grant_token(&l1));
        assert!(!is_valid_cap_grant_token("cap_too_short"));
    }

    #[test]
    fn safe_next_path_rejects_open_redirects() {
        assert_eq!(validate_safe_next_path("/"), Some("/".to_owned()));
        assert_eq!(
            validate_safe_next_path("/d/my-doc?tab=1"),
            Some("/d/my-doc?tab=1".to_owned())
        );
        assert_eq!(
            validate_safe_next_path("/s/resume"),
            Some("/s/resume".to_owned())
        );

        for bad in [
            "",
            "https://evil.com/phish",
            "http://evil.com",
            "//evil.com/path",
            "/foo//bar",
            "/\\evil.com",
            "/foo\\bar",
            "relative/path",
            "javascript:alert(1)",
            "/ok\r\nSet-Cookie: evil=1",
            "\t/ok",
            "/ok\r",
            "\u{00a0}/ok",
            "/d/caf\u{00e9}",
            "/d/test\x00null",
            "/d/test\x7fdel",
            "/d/doc?next=https://evil.com",
        ] {
            assert_eq!(
                validate_safe_next_path(bad),
                None,
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn argon2id_hash_and_verify_roundtrip() {
        let hash = hash_password_async("correct-horse-battery-staple".to_owned())
            .await
            .expect("hash password");
        assert!(hash.starts_with("$argon2id$"));
        assert!(
            verify_password_async("correct-horse-battery-staple".to_owned(), hash.clone())
                .await
                .unwrap()
        );
        assert!(!verify_password_async("wrong-password".to_owned(), hash)
            .await
            .unwrap());
        assert!(!verify_dummy_password_async("any-password".to_owned())
            .await
            .unwrap());
    }
}
