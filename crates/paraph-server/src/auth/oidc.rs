use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreErrorResponseType,
    CoreGenderClaim, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm,
    CoreProviderMetadata, CoreRevocableToken, CoreRevocationErrorResponse,
    CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AccessTokenHash, AdditionalClaims, AuthorizationCode, ClaimsVerificationError, Client,
    ClientId, ClientSecret, CsrfToken, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, IdTokenFields, IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, StandardErrorResponse, StandardTokenResponse,
    TokenResponse,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::auth::tokens::{constant_time_eq, generate_random_base62};
use crate::config::OidcConfig;
use crate::error::ServerError;

const OIDC_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const OIDC_FLOW_TTL: Duration = Duration::from_secs(600);
const OIDC_DISCOVERY_TTL: Duration = Duration::from_secs(3600);
const MAX_PENDING_OIDC_FLOWS: usize = 4096;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GroupAdditionalClaims {
    #[serde(flatten)]
    values: serde_json::Map<String, serde_json::Value>,
}

impl GroupAdditionalClaims {
    fn groups(&self, path: &str) -> Result<Option<Vec<String>>, ServerError> {
        let value = self.values.get(path).or_else(|| {
            let mut parts = path.split('.');
            let root = self.values.get(parts.next()?)?;
            parts.try_fold(root, |value, key| value.get(key))
        });
        let Some(value) = value else { return Ok(None) };
        let invalid = || ServerError::Unauthorized {
            code: "OIDC_GROUPS_INVALID",
            message: "group claim must be an array of nonempty strings".into(),
        };
        value
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|g| !g.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or_else(invalid)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }
}

impl AdditionalClaims for GroupAdditionalClaims {}

type ParaphOidcTokenResponse = StandardTokenResponse<
    IdTokenFields<
        GroupAdditionalClaims,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >,
    CoreTokenType,
>;

type ParaphOidcClient = Client<
    GroupAdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    ParaphOidcTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

struct PendingOidcFlow {
    csrf_state: String,
    nonce: Nonce,
    pkce_verifier: PkceCodeVerifier,
    next_path: String,
    native: bool,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
pub struct OidcLoginStart {
    pub flow_id: String,
    pub authorize_url: String,
}

#[derive(Debug, Clone)]
pub struct OidcVerifiedUser {
    pub issuer: String,
    pub subject: String,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub groups: Vec<String>,
    pub next_path: String,
}

struct CachedOidcClient {
    client: ParaphOidcClient,
    fetched_at: Instant,
}

#[derive(Clone)]
pub struct OidcRuntime {
    config: OidcConfig,
    redirect_url: String,
    http_client: openidconnect::reqwest::Client,
    cached_client: Arc<RwLock<Option<CachedOidcClient>>>,
    pending_flows: Arc<Mutex<HashMap<String, PendingOidcFlow>>>,
}

impl OidcRuntime {
    pub fn new(config: OidcConfig, public_url: &str) -> Result<Self, ServerError> {
        let http_client = openidconnect::reqwest::ClientBuilder::new()
            .timeout(OIDC_HTTP_TIMEOUT)
            // SSRF mitigation per openidconnect crate security guidance.
            .redirect(openidconnect::reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| {
                ServerError::AuthUpstream(format!("failed to construct OIDC HTTP client: {err}"))
            })?;

        let redirect_url = format!(
            "{}/api/v1/auth/oidc/callback",
            public_url.trim().trim_end_matches('/')
        );

        Ok(Self {
            config,
            redirect_url,
            http_client,
            cached_client: Arc::new(RwLock::new(None)),
            pending_flows: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn allowed_groups(&self) -> &[String] {
        &self.config.allowed_groups
    }

    async fn get_or_discover_client(
        &self,
        force_refresh: bool,
    ) -> Result<ParaphOidcClient, ServerError> {
        if !force_refresh {
            let guard = self.cached_client.read().await;
            if let Some(cached) = guard.as_ref() {
                if cached.fetched_at.elapsed() < OIDC_DISCOVERY_TTL {
                    return Ok(cached.client.clone());
                }
            }
        }

        let issuer = IssuerUrl::new(self.config.issuer_url.trim().to_owned()).map_err(|err| {
            ServerError::ConfigInvalid {
                field: "oidc.issuer_url",
                message: format!("invalid OIDC issuer_url: {err}"),
            }
        })?;

        let metadata = CoreProviderMetadata::discover_async(issuer, &self.http_client)
            .await
            .map_err(|err| ServerError::AuthUpstream(format!("OIDC discovery failed: {err}")))?;

        let redirect = RedirectUrl::new(self.redirect_url.clone()).map_err(|err| {
            ServerError::ConfigInvalid {
                field: "app.public_url",
                message: format!("invalid OIDC redirect URL '{}': {err}", self.redirect_url),
            }
        })?;

        let client = Client::from_provider_metadata(
            metadata,
            ClientId::new(self.config.client_id.trim().to_owned()),
            self.config
                .client_secret
                .as_deref()
                .map(|s| ClientSecret::new(s.to_owned())),
        )
        .set_redirect_uri(redirect);

        let mut guard = self.cached_client.write().await;
        *guard = Some(CachedOidcClient {
            client: client.clone(),
            fetched_at: Instant::now(),
        });
        Ok(client)
    }

    pub async fn start_login(
        &self,
        next_path: String,
        native: bool,
    ) -> Result<OidcLoginStart, ServerError> {
        let client = self.get_or_discover_client(false).await?;
        let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();

        let mut req = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(pkce_challenge);

        if self.config.scopes.is_empty() {
            req = req
                .add_scope(Scope::new("email".to_owned()))
                .add_scope(Scope::new("profile".to_owned()));
        } else {
            for scope in &self.config.scopes {
                let trimmed = scope.trim();
                if !trimmed.is_empty() && trimmed != "openid" {
                    req = req.add_scope(Scope::new(trimmed.to_owned()));
                }
            }
        }

        let (auth_url, csrf_state, nonce) = req.url();
        let flow_id = generate_random_base62(32);
        let now = Instant::now();

        {
            let mut flows = self.pending_flows.lock().unwrap_or_else(|e| e.into_inner());
            flows.retain(|_, flow| flow.expires_at > now);
            if flows.len() >= MAX_PENDING_OIDC_FLOWS {
                if let Some(oldest_key) = flows
                    .iter()
                    .min_by_key(|(_, f)| f.expires_at)
                    .map(|(k, _)| k.clone())
                {
                    flows.remove(&oldest_key);
                }
            }
            flows.insert(
                flow_id.clone(),
                PendingOidcFlow {
                    csrf_state: csrf_state.secret().clone(),
                    nonce,
                    pkce_verifier,
                    next_path,
                    native,
                    expires_at: now + OIDC_FLOW_TTL,
                },
            );
        }

        Ok(OidcLoginStart {
            flow_id,
            authorize_url: auth_url.to_string(),
        })
    }

    pub fn is_native_callback(&self, state: &str) -> bool {
        self.pending_flows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|flow| {
                flow.native
                    && flow.expires_at > Instant::now()
                    && constant_time_eq(flow.csrf_state.as_bytes(), state.as_bytes())
            })
    }

    pub async fn complete_callback(
        &self,
        flow_id: &str,
        code: &str,
        state: &str,
        native: bool,
    ) -> Result<OidcVerifiedUser, ServerError> {
        let flow = {
            let mut flows = self.pending_flows.lock().unwrap_or_else(|e| e.into_inner());
            if flows.get(flow_id).is_some_and(|flow| flow.native == native) {
                flows.remove(flow_id)
            } else {
                None
            }
        };

        let Some(flow) = flow else {
            return Err(ServerError::Unauthorized {
                code: "OIDC_STATE_INVALID",
                message: "OIDC login session expired or not found; please try signing in again"
                    .to_owned(),
            });
        };

        if Instant::now() >= flow.expires_at {
            return Err(ServerError::Unauthorized {
                code: "OIDC_STATE_EXPIRED",
                message: "OIDC login state has expired; please try signing in again".to_owned(),
            });
        }

        if !constant_time_eq(flow.csrf_state.as_bytes(), state.as_bytes()) {
            return Err(ServerError::Unauthorized {
                code: "OIDC_STATE_MISMATCH",
                message: "OIDC state verification failed".to_owned(),
            });
        }

        let mut client = self.get_or_discover_client(false).await?;
        let token_request = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|err| {
                ServerError::AuthUpstream(format!("OIDC provider missing token endpoint: {err}"))
            })?;

        let token_response = token_request
            .set_pkce_verifier(flow.pkce_verifier)
            .request_async(&self.http_client)
            .await
            .map_err(|err| {
                ServerError::AuthUpstream(format!("OIDC token exchange failed: {err}"))
            })?;

        let id_token = token_response.id_token().ok_or_else(|| {
            ServerError::AuthUpstream("OIDC token response did not include an id_token".to_owned())
        })?;

        let initial_claims_res = {
            let verifier = client.id_token_verifier();
            id_token.claims(&verifier, &flow.nonce).cloned()
        };

        let claims = match initial_claims_res {
            Ok(c) => c,
            Err(ClaimsVerificationError::SignatureVerification(_)) => {
                // Invalidate cached JWKS/discovery metadata once and retry verification in case
                // the OIDC provider rotated its signing keys.
                {
                    let mut guard = self.cached_client.write().await;
                    *guard = None;
                }
                client = self.get_or_discover_client(true).await?;
                let fresh_verifier = client.id_token_verifier();
                id_token
                    .claims(&fresh_verifier, &flow.nonce)
                    .cloned()
                    .map_err(|err| ServerError::Unauthorized {
                        code: "OIDC_TOKEN_INVALID",
                        message: format!("ID token verification failed: {err}"),
                    })?
            }
            Err(err) => {
                return Err(ServerError::Unauthorized {
                    code: "OIDC_TOKEN_INVALID",
                    message: format!("ID token verification failed: {err}"),
                });
            }
        };

        let active_verifier = client.id_token_verifier();
        if let Some(expected_at_hash) = claims.access_token_hash() {
            let signing_alg = id_token
                .signing_alg()
                .map_err(|err| ServerError::Unauthorized {
                    code: "OIDC_TOKEN_INVALID",
                    message: format!("invalid ID token signing algorithm: {err}"),
                })?;
            let signing_key = id_token.signing_key(&active_verifier).map_err(|err| {
                ServerError::Unauthorized {
                    code: "OIDC_TOKEN_INVALID",
                    message: format!("unable to locate ID token signing key: {err}"),
                }
            })?;
            let actual_at_hash = AccessTokenHash::from_token(
                token_response.access_token(),
                signing_alg,
                signing_key,
            )
            .map_err(|err| ServerError::Unauthorized {
                code: "OIDC_TOKEN_INVALID",
                message: format!("access token hash calculation failed: {err}"),
            })?;
            if actual_at_hash != *expected_at_hash {
                return Err(ServerError::Unauthorized {
                    code: "OIDC_AT_HASH_MISMATCH",
                    message: "OIDC access token hash mismatch".to_owned(),
                });
            }
        }

        let mut groups = claims
            .additional_claims()
            .groups(&self.config.groups_claim)?;
        if groups.is_none()
            && (!self.config.allowed_groups.is_empty()
                || !self.config.admin_groups.is_empty()
                || self.config.sync_groups_to_teams)
        {
            if let Ok(userinfo_req) = client.user_info(
                token_response.access_token().to_owned(),
                Some(claims.subject().clone()),
            ) {
                let userinfo = userinfo_req
                    .request_async::<GroupAdditionalClaims, _, CoreGenderClaim>(&self.http_client)
                    .await
                    .map_err(|_| {
                        ServerError::AuthUpstream("could not verify userinfo group claims".into())
                    })?;
                groups = userinfo
                    .additional_claims()
                    .groups(&self.config.groups_claim)?;
            }
        }

        let groups = groups.unwrap_or_default();
        let issuer = claims.issuer().as_str().to_owned();
        let subject = claims.subject().as_str().to_owned();
        if claims.email_verified() != Some(true) {
            return Err(ServerError::Unauthorized {
                code: "OIDC_EMAIL_UNVERIFIED",
                message: "OIDC ID token must provide a verified email address".to_owned(),
            });
        }
        let email = claims
            .email()
            .map(|e| e.as_str().trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .ok_or_else(|| ServerError::Unauthorized {
                code: "OIDC_EMAIL_MISSING",
                message: "OIDC ID token did not provide an email claim".to_owned(),
            })?;

        let display_name = claims
            .name()
            .and_then(|localized| localized.get(None))
            .map(|n| n.as_str().trim().to_owned())
            .filter(|n| !n.is_empty())
            .or_else(|| {
                claims
                    .preferred_username()
                    .map(|u| u.as_str().trim().to_owned())
                    .filter(|u| !u.is_empty())
            })
            .unwrap_or_else(|| email.split('@').next().unwrap_or(&email).to_owned());

        let avatar_url = claims
            .picture()
            .and_then(|localized| localized.get(None))
            .map(|p| p.as_str().trim().to_owned())
            .filter(|p| p.starts_with("https://") || p.starts_with("http://"));

        if !self.config.allowed_groups.is_empty() {
            let allowed = groups.iter().any(|g| {
                self.config
                    .allowed_groups
                    .iter()
                    .any(|req_group| req_group == g)
            });
            if !allowed {
                return Err(ServerError::Forbidden {
                    code: "GROUP_NOT_ALLOWED",
                    message: "your account does not belong to an allowed OIDC group".to_owned(),
                });
            }
        }

        Ok(OidcVerifiedUser {
            issuer,
            subject,
            email,
            display_name,
            avatar_url,
            groups,
            next_path: flow.next_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_exact_keys_before_nested_paths() {
        let claims: GroupAdditionalClaims = serde_json::from_value(json!({
            "https://app.example.com/groups":["namespaced"],
            "realm_access.roles":["exact"],
            "realm_access":{"roles":["nested"],"teams":["staff"]}
        }))
        .unwrap();
        for (key, expected) in [
            ("https://app.example.com/groups", "namespaced"),
            ("realm_access.roles", "exact"),
            ("realm_access.teams", "staff"),
        ] {
            assert_eq!(claims.groups(key).unwrap().unwrap(), [expected]);
        }
    }
    #[test]
    fn rejects_malformed_group_claims_without_using_partial_memberships() {
        for roles in [json!("staff"), json!(["staff", 3]), json!(["staff", " "])] {
            let claims: GroupAdditionalClaims =
                serde_json::from_value(json!({"realm_access": {"roles": roles}})).unwrap();
            assert!(matches!(
                claims.groups("realm_access.roles"),
                Err(ServerError::Unauthorized {
                    code: "OIDC_GROUPS_INVALID",
                    ..
                })
            ));
        }
    }
}
