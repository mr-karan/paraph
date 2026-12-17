# Authentication

Paraph refuses to start without an authentication method. Configure at least one of:

- **OIDC** for your team, through Authentik, Keycloak, Pocket ID, Authelia, Google, Okta, or any OpenID Connect provider.
- **Local administrator**, an email and password account for bootstrap and break-glass access.
- **Development access**, for a loopback-only local instance.

Guests without an account open documents through **share links**, which carry a role and optional expiry, use limit, and sign-in requirement.

## OIDC

Paraph uses the authorization code flow with PKCE (`S256`) and requires an ID token with an email address and `email_verified=true`. Users are created on first sign-in.

### Register the client

| Setting | Value |
| :--- | :--- |
| Client type | Confidential (with secret) or public (PKCE only) |
| Redirect URI | `https://docs.example.com/api/v1/auth/oidc/callback` |
| Scopes | `openid email profile`, plus any scope that emits group claims |

### Configure Paraph

```toml
[oidc]
issuer_url = "https://auth.example.com/application/o/paraph/"
client_id = "paraph"
client_secret = "from-your-provider"
display_name = "Company SSO"          # label on the sign-in button
scopes = ["openid", "email", "profile"]
groups_claim = "groups"                # nested paths such as realm_access.roles work
allowed_groups = ["paraph-users"]      # optional sign-in allowlist
admin_groups = ["paraph-admins"]       # optional instance administrators
sync_groups_to_teams = false
```

Every key has an environment override: `PARAPH__OIDC__ISSUER_URL`, `PARAPH__OIDC__CLIENT_ID`, `PARAPH__OIDC__CLIENT_SECRET`, `PARAPH__OIDC__DISPLAY_NAME`, `PARAPH__OIDC__SCOPES`, `PARAPH__OIDC__GROUPS_CLAIM`, `PARAPH__OIDC__ALLOWED_GROUPS`, `PARAPH__OIDC__ADMIN_GROUPS`, `PARAPH__OIDC__SYNC_GROUPS_TO_TEAMS`. List values are comma-separated.

### Groups, administrators, and teams

- `allowed_groups` rejects sign-in for users outside the listed groups.
- With `admin_groups` set, each sign-in promotes users in those groups to instance administrator and demotes users outside them, except the last remaining administrator.
- With `sync_groups_to_teams = true`, each sign-in updates membership of teams that an administrator bound to provider groups in `/admin`.

Without `admin_groups`, promote users by hand in `/admin` while signed in as an administrator.

### Authentik

1. Create an OAuth2/OpenID provider with the redirect URI above and signing key set.
2. Create an application that uses the provider. The issuer is `https://auth.example.com/application/o/<application-slug>/`.
3. Check that a scope mapping on the provider emits a `groups` claim. Authentik's default `profile` mapping does. If you use a custom mapping, add its scope to `scopes`.

### Keycloak

1. Create an OpenID Connect client with **Standard flow** on and the redirect URI above. Set **PKCE method** to `S256`.
2. The issuer is the realm URL, such as `https://sso.example.com/realms/docs`.
3. Add a **Group Membership** mapper to the client's dedicated scope with **Token Claim Name** `groups`. Turn **Full group path** off if you list plain group names in `allowed_groups` and `admin_groups`.
4. To use realm roles instead, set `groups_claim = "realm_access.roles"`.

### Other providers

Use the issuer from the provider's `/.well-known/openid-configuration`. Request `openid`, `email`, and `profile` plus whatever scope adds group claims. Paraph reads groups from the ID token or the UserInfo response.

## Local administrator

The local administrator signs in with an email and password at the sign-in page (`POST /api/v1/auth/local/login`). Use it to bootstrap an instance before OIDC is set up, or as break-glass access when the provider is down.

```dotenv
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD='a-long-generated-password'
```

- Paraph hashes the password with Argon2id at startup and stores only the hash. Change the value and restart to rotate it. In Compose, run `up -d` to recreate the container, because `restart` keeps the old environment.
- Login attempts are rate limited per client IP and per email. Set `server.trusted_proxies` behind a reverse proxy so the limit applies to real client addresses.
- `auth.disable_local = true` (`PARAPH__AUTH__DISABLE_LOCAL=true`) turns local sign-in off entirely. The endpoint then returns `403`.

Prefer a secret manager or a `0600` env file for the password. Do not commit it.

## Sessions

Sessions use an `HttpOnly` cookie with a sliding lifetime of `auth.session_ttl_days` (14 days by default). When `app.public_url` is `https://` or a loopback address, cookies use the `__Host-` prefix and the `Secure` flag. Administrators can revoke a user's sessions from `/admin`.

## Share links

Owners create share links from the Share dialog. Each link has a role (`View`, `Comment`, `Suggest`, or `Edit`), optional expiry and use limit, and can require sign-in. Paraph stores only a SHA-256 hash of the token. Opening `/s/<token>` sets a document-scoped capability cookie and redirects to the document, so the token does not stay in the address bar or browser history.

## Development access

For a local instance with no sign-in:

```sh
PARAPH__AUTH__DEV_OPEN_ACCESS=true paraph serve
```

Every request then acts as the document owner. Paraph refuses this setting unless `server.listen` is a loopback address (`127.0.0.1`, `[::1]`, or `localhost`), so it cannot be exposed by accident. Do not use it in a container that publishes its port.

## API tokens

Agents and scripts authenticate with scoped bearer tokens instead of sessions. See [MCP and AI agents](mcp-agents.md).
