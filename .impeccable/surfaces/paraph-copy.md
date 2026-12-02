# paraph.page copy deck

Every visible string and metadata string on `site/index.html`, in page order. Facts come from `README.md`, `docs/mcp-agents.md`, `docs/git-sync.md`, `docs/self-hosting.md` and `PRODUCT.md`. The example document uses invented demo content and placeholder names.

## Metadata

- Title: Paraph: review Markdown documents together
- Description: Paraph is a self-hosted editor for Markdown. People and AI agents suggest edits, comment, and approve. Documents stay plain Markdown.
- OG and Twitter title: Paraph: review Markdown documents together
- OG and Twitter description: Self-hosted Markdown editor. People and AI agents suggest edits, comment, and approve.
- OG image alt: Paraph example document with a suggestion from an AI agent and an approval marked outdated.

## Header

- Wordmark: Paraph
- Nav: Agents
- Nav: Self-hosting
- Nav: Docs
- Nav: GitHub
- Skip link: Skip to content

## Hero

- Headline: Review Markdown documents together.
- Lead: Paraph is a self-hosted editor for Markdown, where people and AI agents suggest edits, comment, and approve.
- Button: Self-host Paraph
- Link: View on GitHub

## Example document (interactive)

- Hint: Try it: accept or reject a suggestion.
- Breadcrumb: Platform / RFCs
- Approval badge: Approved by Priya Nair
- Approval badge, outdated: Approved by Priya Nair, now outdated (1 edit)
- Approval badge, outdated: Approved by Priya Nair, now outdated (2 edits)
- Link button: Diff since approval
- Toolbar group label: View. Buttons: Rich, Markdown
- Toolbar group label: Mode. Buttons: Suggesting, Viewing
- Sidebar folder: Platform
- Sidebar item: RFC-012: Caching
- Sidebar item: RFC-031: Rate limits (selected)
- Strip count: No suggestions / 1 suggestion / 3 suggestions
- Strip button: Accept all
- Strip button: Reject all
- Strip button: Reset example
- Card button: Accept
- Card button: Reject

Document body:

- Heading: RFC-031: Rate limits for the public API
- Paragraph: The public API has no request limits. One client that retries in a tight loop can slow search for everyone. We cannot tell it to back off.
- Comment, Priya Nair: How often does this happen?
- Reply, Tomas Berg: Twice last quarter. @platform has the incident notes.
- Heading: Limits
- Paragraph: Each API token may send 100 requests per minute. A request over the limit gets a 429 response with a Retry-After header.
- Suggestion card, Tomas Berg: Replace "100" with "300"
- Paragraph: Limits apply per token, and per source IP for requests without a token.
- Suggestion card, security-reviewer (agent): Add ", and per source IP for requests without a token"
- Paragraph: Internal services call the API with their own tokens. They keep the current behavior until each team opts in.
- Heading: Rollout
- Paragraph: Enable the limiter for every token on the first day, in log-only mode for a week, then enforce it.
- Suggestion card, Tomas Berg: Replace "for every token on the first day"

## Promises (screen-reader heading: Why Paraph)

- Headline: Your server, your documents.
- Body: Paraph runs as one binary on your server. Its database is SQLite or PostgreSQL.
- Headline: Documents stay Markdown.
- Body: Every document is plain GitHub Flavored Markdown. Export it, or sync it both ways with Git.
- Headline: Agents suggest. People decide.
- Body: AI agents connect over MCP. With a Suggest token, an agent's edits become suggestions with its name on them.
- Headline: Approvals show when they go outdated.
- Body: An approval records the exact version it approved. Later edits mark it outdated and show a diff.

## Features

### Suggestions

- Body: In Suggesting mode, each edit shows as an insertion or a deletion. Someone with edit access accepts or rejects each one, or all at once.
- Visual labels: Accept, Reject

### Comments

- Body: Comments stay next to the text they discuss. Mention people with @user and teams with @team.
- Visual text: A Retry-After header tells the client when to try again.
- Visual thread: Tomas Berg: Twice last quarter. @platform has the incident notes.

### Approvals

- Body: A reviewer approves the document, and Paraph records the exact version. When the document changes, the approval shows as outdated, with a diff since approval.
- Visual states: Approved by Priya Nair / 2 edits since approval / Approved by Priya Nair, now outdated / Diff since approval

### Rich text and Markdown

- Body: Write in the rich editor, or switch to the Markdown source. Both edit the same document, so comments and suggestions stay when you switch.
- Visual labels: Rich, Markdown

### Git sync

- Body: Each document maps to a Markdown file in a Git repository. Run `paraph git-sync`, and a Git edit that conflicts with a document change arrives as a suggestion.
- Visual path: Engineering/RFCs/caching-rfc.md
- Visual note: Suggested by git-sync

## AI agents

- Heading: AI agents
- Body: Paraph serves MCP over HTTP at `/mcp`. Create a token with Suggest access at `/settings/tokens`, then add Paraph to your client.
- Body: A Suggest token cannot accept or reject suggestions, even on documents you own. Clients that only speak stdio can run `paraph mcp`.
- Link: MCP and agents guide
- Code button: Copy / Copied / Copy failed

## Self-hosting

- Heading: Self-hosting
- Body: Paraph is one Rust binary with the web app inside. Run it with Docker Compose and SQLite:
- Body: Paraph listens on `127.0.0.1:8080`. Add a TLS reverse proxy in front. `deploy/Caddyfile` works as is.
- Body: For PostgreSQL, add `POSTGRES_PASSWORD` to `deploy/.env`, then use `docker-compose.postgres.yml`.
- Body: From source:
- Body: Open `http://127.0.0.1:8080`. Development access skips sign-in and works only on a loopback address.

## Docs

- Heading: Docs
- Link: Self-hosting. Compose, systemd, reverse proxies, configuration, metrics, backup and restore.
- Link: Authentication. OIDC, the local administrator, sessions and share links.
- Link: MCP and AI agents. The MCP endpoint, the stdio bridge, scoped tokens and Suggest-only agents.
- Link: Git sync. Layout, manifest, conflicts and scheduling.
- Link: Architecture. The Rust server, the shared WASM core, Loro and storage.

## Footer

- Body: Paraph is free software under the AGPL-3.0 license.
- Link: Source
- Link: Security
