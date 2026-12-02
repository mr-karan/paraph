<div align="center">

<img src="site/assets/paraph-mark.svg" alt="" width="56" height="56">

# Paraph

**Collaborative Markdown with review-grade redlines.**

A self-hosted editor where people and AI agents co-write, suggest changes, and sign off on documents that stay clean GitHub Flavored Markdown.

[Website](https://paraph.page) · [Live demo](https://demo.paraph.page) · [Docs](docs/self-hosting.md) · [Releases](https://github.com/mr-karan/paraph/releases)

[![CI](https://github.com/mr-karan/paraph/actions/workflows/ci.yml/badge.svg)](https://github.com/mr-karan/paraph/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/mr-karan/paraph?sort=semver)](https://github.com/mr-karan/paraph/releases)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)

</div>

## Why Paraph

**Real redlines on real Markdown.** Suggesting mode records insertions, deletions, and formatting changes as tracked suggestions, including suggestions inside other suggestions and across blocks. Editors accept or reject each one. The server validates every suggestion before it is stored, so a reviewer cannot slip in a direct edit.

**Rich and raw, without loss.** Write in a calm WYSIWYG editor or flip to the Markdown source in CodeMirror. Both edit the same CRDT, and switching keeps comment anchors and open suggestions on untouched blocks. Export is plain GFM that drops into Git.

**Humans and agents review together.** A built-in MCP server at `/mcp` lets Claude, Cursor, or any MCP client read documents and propose changes. Give an agent a `Suggest` token and its edits arrive as attributed redlines for a human to accept, never as silent rewrites.

**Sign-off that knows when it is stale.** Request review from people or teams. An approval records exactly what was approved. As soon as the document changes, Paraph marks the approval outdated and shows the edit count and a diff since sign-off.

**One binary.** The Rust server embeds the web app and runs on SQLite or PostgreSQL. The same Rust domain core runs natively on the server and as WASM in the browser, so both sides enforce identical rules.

## Screenshots

| Light | Dark |
| :---: | :---: |
| ![Paraph editor in light theme](docs/screenshots/paraph-light.png) | ![Paraph editor in dark theme](docs/screenshots/paraph-dark.png) |

## How it compares

| | Paraph | HedgeDoc | Outline | Google Docs | GitHub PRs |
| :--- | :---: | :---: | :---: | :---: | :---: |
| Self-hosted | Single binary | Node.js app | Node.js, PostgreSQL, Redis | No | Enterprise Server only |
| Real-time co-editing | Loro CRDT | OT | Yjs CRDT | OT | No |
| Lossless rich and raw Markdown | Yes | Source and preview | Import and export | No | Source only |
| Suggesting mode with redlines | Yes | No | No | Yes | Line suggestions |
| AI agents propose redlines over MCP | Yes | No | No | No | No |
| Approvals that go stale on edit | Yes | No | No | Approvals on Workspace plans | Optional branch rule |
| SQLite and PostgreSQL | Both | Both | PostgreSQL | Hosted | Hosted |

Comparison as of December 2026. Corrections are welcome.

## Features

**Writing**

- Real-time co-editing with live cursors and presence, offline tolerance for an open tab, and collaborative undo.
- Rich mode (Tiptap/ProseMirror) and Markdown mode (CodeMirror 6) over one document.
- `/` slash commands for headings, lists, tasks, tables, code, Mermaid diagrams, and KaTeX math blocks.
- Syntax highlighting, lazy-loaded Mermaid, an outline rail, document templates, and a print stylesheet.
- Image attachments stored beside the database.

**Reviewing**

- Editing, Suggesting, and Viewing modes gated by role: `Owner`, `Edit`, `Suggest`, `Comment`, `View`.
- Margin comment threads anchored to text, with `@user` and `@team` mentions and a resolved drawer.
- Review requests, approvals, and change requests with staleness detection.
- Version history with named versions, author-colored diffs, and restore.
- Notifications inbox with live updates, email over SMTP, and signed webhooks.

**Organizing**

- Personal and team spaces with nested folders, tags, and full-text search.
- `[[wiki-links]]` between documents with a backlinks list.
- Share links with role, expiry, use limit, password, and sign-in requirement.

**Integrating**

- MCP over Streamable HTTP at `/mcp`, plus a `paraph mcp` stdio bridge, with role-capped and scoped API tokens.
- Two-way `paraph git-sync` between a team's documents and a Markdown directory in Git.
- Export as Markdown, CriticMarkup, or a `.zip` review bundle with the CRDT snapshot and attachments.
- OIDC sign-in (Authentik, Keycloak, and others) with group allowlists, admin groups, and team sync, plus a local administrator account.
- Prometheus metrics, health endpoints, audit log, and portable `backup` and `restore` across SQLite and PostgreSQL.
- An iOS app shell built with Capacitor, and a responsive layout for phones.

## Quick start

### Docker Compose

```sh
git clone https://github.com/mr-karan/paraph && cd paraph
cat > deploy/.env <<'EOF'
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD='replace-with-a-generated-password'
EOF
chmod 600 deploy/.env

# SQLite
docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml up -d

# or PostgreSQL (add POSTGRES_PASSWORD to deploy/.env first)
docker compose --env-file deploy/.env -f deploy/docker-compose.postgres.yml up -d
```

Paraph listens on `127.0.0.1:8080`. Put a TLS reverse proxy in front of it; [`deploy/Caddyfile`](deploy/Caddyfile) is a working example.

### Release binary with systemd

Download the tarball for Linux (`x86_64`, `aarch64`) or macOS (`aarch64`) from [Releases](https://github.com/mr-karan/paraph/releases), verify it against `SHA256SUMS`, and install [`deploy/paraph.service`](deploy/paraph.service) with a copy of [`config.sample.toml`](config.sample.toml). The [self-hosting guide](docs/self-hosting.md#single-binary-with-systemd) has every step.

### From source

```sh
nix develop
just web-install
just release
PARAPH__AUTH__DEV_OPEN_ACCESS=true target/release/paraph serve
```

Open <http://127.0.0.1:8080>. Development access skips sign-in and only works on a loopback address.

## Documentation

| Guide | Covers |
| :--- | :--- |
| [Self-hosting](docs/self-hosting.md) | Compose, systemd, Caddy and Nginx, trusted proxies, configuration, metrics, backup and restore |
| [Authentication](docs/authentication.md) | OIDC with Authentik, Keycloak, and others, the local administrator, sessions, share links, dev mode |
| [MCP and AI agents](docs/mcp-agents.md) | `/mcp`, `paraph mcp`, scoped tokens, tools, Suggest-only agents |
| [Git sync](docs/git-sync.md) | `paraph git-sync` layout, manifest, conflicts, scheduling |
| [Architecture](docs/architecture.md) | Rust server, shared WASM core, Loro CRDT, storage |
| [Product spec](docs/spec.md), [Design system](docs/design.md) | The original design documents |

## CLI

```
paraph serve       [--config PATH]
paraph mcp         [--url URL] [--token TOKEN]
paraph backup      --out PATH [--config PATH]
paraph restore     --in PATH --confirm-empty-target [--config PATH]
paraph export-all  --out PATH [--config PATH]
paraph git-sync    --repo PATH [--team SLUG] [--direction both|pull|push] [--push] [--dry-run]
```

Every setting in [`config.sample.toml`](config.sample.toml) can be overridden with a `PARAPH__SECTION__KEY` environment variable.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the dev shell, `just check`, and the codebase layout. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

Paraph is free software under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). If you run a modified version as a network service, the AGPL requires you to offer its source to that service's users.

`packages/loro-prosemirror` is a fork of [loro-dev/loro-prosemirror](https://github.com/loro-dev/loro-prosemirror) and keeps its [MIT license](packages/loro-prosemirror/LICENSE). Bundled fonts are under the SIL Open Font License; see [`web/public/fonts/OFL-NOTICE.txt`](web/public/fonts/OFL-NOTICE.txt).
