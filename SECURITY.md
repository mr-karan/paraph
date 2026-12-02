# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability**, or go to <https://github.com/mr-karan/paraph/security/advisories/new>.

Do not open a public issue, pull request, or discussion for a suspected vulnerability.

Include:

- The affected version (`paraph --version`) and deployment (container, binary, database backend).
- Steps to reproduce, or a proof of concept.
- The impact you expect: data exposure, privilege escalation, denial of service, or other.

You should get an acknowledgement within 3 working days. We will agree on a disclosure date with you, credit you in the advisory unless you prefer otherwise, and publish a fixed release before details become public.

## Supported versions

| Version | Supported |
| :--- | :--- |
| `0.1.x` | Yes |
| Older | No |

Security fixes ship as patch releases on the latest minor version.

## Security model

Paraph is designed for a self-hosted instance serving a team that trusts its operator. The server sees document plaintext; there is no end-to-end encryption.

### Authentication

- OIDC uses the authorization code flow with PKCE `S256` and requires `email_verified=true`.
- The optional local administrator password is hashed with Argon2id. Local sign-in is rate limited per client IP and per email, and can be disabled with `auth.disable_local`.
- Session cookies are `HttpOnly`, and use the `__Host-` prefix with `Secure` when the public URL is HTTPS.
- `auth.dev_open_access` is refused unless the server listens on a loopback address.

### Capability tokens

Share links, API tokens, and sessions are random bearer secrets. Paraph stores only their SHA-256 hashes.

- **Share links** carry a role, optional expiry, use limit, password, and sign-in requirement. Redeeming one sets a document-scoped capability cookie and redirects, so the token leaves the address bar. `Referrer-Policy: no-referrer` is sent on every response.
- **API tokens** carry a role ceiling and a scope (all, one team, or one document). A request acts with the lower of the ceiling and the user's own role on the document. Admin access needs an instance administrator, an `Owner` ceiling, and full scope.

### Redline validation

Users with the `Suggest` role send CRDT updates directly over the WebSocket. The server never trusts the client's claim that an update is only a suggestion. Each update is applied to a shadow copy and checked by `paraph-core` before it is persisted or broadcast:

1. No deletion of baseline text or of another user's suggestion.
2. Every insertion is marked as a suggestion by this actor.
3. No stripping of formatting marks and no forged Accept or Reject.
4. Nested suggestions link to the correct parent.
5. The result fits the GFM schema and `server.max_doc_bytes`.

An update that fails any check is rejected, the peer gets an error, and the attempt is recorded in the audit log. `View` and `Comment` peers cannot send document updates at all.

### Transport and browser

- The WebSocket and `/mcp` endpoints check the `Origin` header against `app.public_url`.
- Responses carry a Content Security Policy, `X-Content-Type-Options: nosniff`, and `Referrer-Policy: no-referrer`.
- Webhooks are signed with HMAC-SHA256 over the timestamp and body, and are refused for private addresses unless `webhooks.allow_private_ips` is set.

### Operator responsibilities

- Serve Paraph over HTTPS behind a reverse proxy, and set `server.trusted_proxies` only to addresses you control.
- Keep `/metrics` off the public internet or protect it with `metrics.bearer_token`.
- Protect the configuration file, the database, the attachment directory, and backups. They contain secrets and document content.
