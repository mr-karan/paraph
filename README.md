<div align="center">

<a href="https://paraph.page"><img src="site/assets/paraph-mark.svg" alt="Paraph" width="64" height="64"></a>

# Paraph

**Collaborative Markdown docs on your server.**

Edit together in real time with suggesting mode, margin comments, approvals and version history.
Write in rich text or Markdown source, and export Markdown at any time.

[Website](https://paraph.page) · [Live demo](https://demo.paraph.page) · [Self-hosting](docs/self-hosting.md) · [MCP and agents](docs/mcp-agents.md)

[![CI](https://github.com/mr-karan/paraph/actions/workflows/ci.yml/badge.svg)](https://github.com/mr-karan/paraph/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/mr-karan/paraph)](https://github.com/mr-karan/paraph/releases/latest)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/editor-dark.png">
  <img src="docs/screenshots/editor-light.png" alt="The Paraph editor. An RFC shows one replacement and two additions in the text. The margin has a card for each suggestion, with Accept and Reject buttons. Two cards are from AI agents." width="900">
</picture>

</div>

## Why Paraph

- **Track changes on Markdown.** In Suggesting mode, each edit shows as an insertion, a deletion or a formatting change. The server checks each suggestion, so a reviewer with `Suggest` access cannot make a direct edit.
- **AI agents suggest, and people decide.** A built-in MCP server connects Claude, Cursor or any MCP client. An agent with a `Suggest` token can only propose changes, and each one carries the agent's name.
- **Approvals that show when they are outdated.** An approval records the version that the reviewer approved. If the document changes, Paraph marks the approval as outdated and offers the diff.
- **Rich text and Markdown source.** Both modes edit the same document. Comments and open suggestions stay in place when you switch.
- **One binary.** The Rust server includes the web app and runs on SQLite or PostgreSQL.

The [live demo](https://demo.paraph.page) signs you in as a guest with one click. Everyone shares the same workspace, and it resets every hour. Open **RFC: One digest per depot** to see suggestions waiting for review.

## Quick start

With Docker Compose and SQLite:

```sh
git clone https://github.com/mr-karan/paraph && cd paraph
(umask 077; cat > deploy/.env) <<EOF
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD=$(head -c 24 /dev/urandom | base64)
EOF
docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml up -d
```

Use your own domain. The generated admin password is in `deploy/.env`. Paraph listens on `127.0.0.1:8080`, so put a TLS reverse proxy in front. To use [`deploy/Caddyfile`](deploy/Caddyfile), change the domain in it and set [trusted proxies](docs/self-hosting.md#trusted-proxies). For PostgreSQL, add a URL-safe `POSTGRES_PASSWORD` to `deploy/.env` and use [`docker-compose.postgres.yml`](deploy/docker-compose.postgres.yml).

The image is `ghcr.io/mr-karan/paraph`, for `linux/amd64` and `linux/arm64`. Release binaries for Linux (x86_64, arm64) and macOS (Apple silicon) are on the [releases page](https://github.com/mr-karan/paraph/releases/latest). The [self-hosting guide](docs/self-hosting.md) covers release binaries with systemd, reverse proxies, OIDC, metrics, and backup and restore.

To try it from source:

```sh
nix develop
just web-install && just release
PARAPH__AUTH__DEV_OPEN_ACCESS=true target/release/paraph serve
```

Then open <http://127.0.0.1:8080>. Development access skips sign-in and works only on a loopback address.

## Features

<table>
<tr>
<td valign="top" width="50%">

**Writing**

- Live co-editing with cursors, presence and collaborative undo
- Rich mode (Tiptap) and Markdown mode (CodeMirror 6) on one document
- `/` commands for tables, tasks, code, Mermaid diagrams and KaTeX math
- Document templates, an outline rail and a print stylesheet
- Image attachments stored beside the database

**Reviewing**

- Editing, Suggesting and Viewing modes, set by role
- Margin comments with `@user` and `@team` mentions
- Review requests, and approvals that show when they are outdated
- Version history with named versions, diffs and restore
- Notification inbox, email over SMTP and signed webhooks

</td>
<td valign="top" width="50%">

**Organizing**

- Personal and team spaces with nested folders, tags and full-text search
- `[[wiki-links]]` between documents, with backlinks
- Share links with role, expiry and password, plus use limits through the API

**Integrating**

- MCP over HTTP at `/mcp` and a `paraph mcp` stdio bridge, with scoped tokens
- Two-way `paraph git-sync` between documents and a Git repository (experimental)
- Export as Markdown, CriticMarkup or a `.zip` review bundle
- CommonMark and GFM import. Relative links, local images, footnotes and raw HTML are not kept yet
- OIDC sign-in for providers that send a verified email, with group allowlists and team sync, plus a local admin
- Prometheus metrics, audit log, and `backup` and `restore` across databases

</td>
</tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/markdown-dark.png">
  <img src="docs/screenshots/markdown-light.png" alt="The same RFC in Markdown mode with the CriticMarkup preview on. The source shows each suggestion and comment as CriticMarkup." width="900">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="site/assets/screens/approvals-dark.png">
  <img src="site/assets/screens/approvals-light.png" alt="The Review and approvals panel. The status is Approved, outdated, plus 1 edit, with a Diff since approval button. Priya Nair approved version 2." width="352">
</picture>

## How it compares

| | Paraph | HedgeDoc | Outline | Google Docs | GitHub PRs |
| :--- | :---: | :---: | :---: | :---: | :---: |
| Self-hosted | Single binary | Node.js app | Node.js, PostgreSQL, Redis | No | Enterprise Server only |
| Real-time co-editing | Loro CRDT | OT | Yjs CRDT | OT | No |
| Rich text and Markdown source | Both, on one document | Source and preview | Rich text, with import and export | Rich text, with import and export | Source and preview |
| Suggesting mode with tracked changes | Yes | No | No | Yes | Line suggestions |
| AI agents over MCP | Tracked suggestions | No | Direct edits | No | Review comments |
| Approvals after an edit | Shown as outdated, with a diff | No | No | Optional reset, on Workspace plans | Optional reset, by branch rule |

As of December 2026. Corrections are welcome.

## AI agents and MCP

Paraph has a built-in [Model Context Protocol](https://modelcontextprotocol.io) server. An agent goes through the same permission checks as a person.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/agent-cards-dark.png">
  <img src="docs/screenshots/agent-cards-light.png" alt="Three suggestion cards from the margin. Claude, an agent that acts for Maya Ferreira, suggests a replacement and explains it in a comment. Cursor, an agent that acts for Priya Nair, replies in the same thread. Priya Nair and Cursor each add a suggestion." width="335">
</picture>

Create a token under **API & MCP** with a `Suggest` role ceiling, then add Paraph to your MCP client:

```json
{
  "mcpServers": {
    "paraph": {
      "type": "http",
      "url": "https://docs.example.com/mcp",
      "headers": { "Authorization": "Bearer ${PARAPH_TOKEN}" }
    }
  }
}
```

With that token the agent can read, comment and suggest. It cannot change the text directly, accept a suggestion or approve a document, even on documents you own. A token with a higher ceiling can.

The [MCP guide](docs/mcp-agents.md) covers the stdio bridge, token scopes, every tool and running several agents on one document.

## Documentation

- [Self-hosting](docs/self-hosting.md): Compose, systemd, reverse proxies, configuration, metrics, backup and restore
- [Authentication](docs/authentication.md): OIDC, the local administrator, sessions and share links
- [MCP and AI agents](docs/mcp-agents.md): `/mcp`, `paraph mcp`, scoped tokens and Suggest-only agents
- [Git sync](docs/git-sync.md): layout, manifest, conflicts and scheduling
- [Architecture](docs/architecture.md): Rust server, shared WASM core, Loro CRDT and storage

Every setting in [`config.sample.toml`](config.sample.toml) has a `PARAPH__SECTION__KEY` environment variable that overrides it. Run `paraph --help` for the CLI (`serve`, `mcp`, `backup`, `restore`, `export-all`, `git-sync`, `seed-demo`).

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers the dev shell, `just check` and the contribution guidelines. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

Paraph is free software under the [GNU Affero General Public License v3.0](LICENSE). If you run a modified version as a network service, the AGPL requires you to offer its source to that service's users.

`packages/loro-prosemirror` is a fork of [loro-dev/loro-prosemirror](https://github.com/loro-dev/loro-prosemirror) under its [MIT license](packages/loro-prosemirror/LICENSE). Bundled fonts are under the SIL Open Font License ([notice](web/public/fonts/OFL-NOTICE.txt)).
