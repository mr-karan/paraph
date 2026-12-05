<div align="center">

<a href="https://paraph.page"><img src="site/assets/paraph-mark.svg" alt="Paraph" width="64" height="64"></a>

# Paraph

**Collaborative Markdown with review-grade redlines.**

Self-hosted editing where people and AI agents co-write, suggest changes and sign off,
and every document stays clean GitHub Flavored Markdown.

[Website](https://paraph.page) · [Live demo](https://demo.paraph.page) · [Self-hosting](docs/self-hosting.md) · [MCP and agents](docs/mcp-agents.md)

[![CI](https://github.com/mr-karan/paraph/actions/workflows/ci.yml/badge.svg)](https://github.com/mr-karan/paraph/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/mr-karan/paraph)](https://github.com/mr-karan/paraph/releases/latest)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)

</div>

## Why Paraph

- **Real redlines on real Markdown.** Suggesting mode tracks insertions, deletions and formatting changes, including suggestions inside suggestions and across blocks. The server validates every suggestion, so a reviewer cannot slip in a direct edit.
- **Rich and raw without loss.** Write in a calm WYSIWYG editor or flip to the Markdown source. Both edit the same CRDT, so comments and open suggestions survive the switch.
- **Agents propose, humans decide.** A built-in MCP server lets Claude, Cursor or any MCP client read documents and propose changes. With a `Suggest` token, an agent's edits arrive as attributed redlines, never silent rewrites.
- **Sign-off that knows when it is stale.** An approval records exactly what was approved. Edit the document and Paraph marks it outdated, with a diff since sign-off.
- **One binary.** The Rust server embeds the web app and runs on SQLite or PostgreSQL. The same Rust core runs on the server and as WASM in the browser, so both sides enforce identical rules.

## Quick start

With Docker Compose and SQLite:

```sh
git clone https://github.com/mr-karan/paraph && cd paraph
cat > deploy/.env <<'EOF'
PARAPH__APP__PUBLIC_URL=https://docs.example.com
PARAPH__AUTH__LOCAL_ADMIN_EMAIL=admin@example.com
PARAPH__AUTH__LOCAL_ADMIN_PASSWORD='replace-with-a-generated-password'
EOF
chmod 600 deploy/.env
docker compose --env-file deploy/.env -f deploy/docker-compose.sqlite.yml up -d
```

Paraph listens on `127.0.0.1:8080`; put a TLS reverse proxy in front ([`deploy/Caddyfile`](deploy/Caddyfile) works as is). For PostgreSQL, add `POSTGRES_PASSWORD` to `deploy/.env` and use [`docker-compose.postgres.yml`](deploy/docker-compose.postgres.yml). The [self-hosting guide](docs/self-hosting.md) covers release binaries with systemd, reverse proxies, OIDC, metrics, and backup and restore.

Release binaries for Linux (x86_64, arm64) and macOS (Apple silicon) are on the [releases page](https://github.com/mr-karan/paraph/releases/latest).

To try it from source:

```sh
nix develop
just web-install && just release
PARAPH__AUTH__DEV_OPEN_ACCESS=true target/release/paraph serve
```

Then open <http://127.0.0.1:8080>. Development access skips sign-in and only works on a loopback address.

## Features

<table>
<tr>
<td valign="top" width="50%">

**Writing**

- Live co-editing with cursors, presence and collaborative undo
- Rich mode (Tiptap) and Markdown mode (CodeMirror 6) over one document
- `/` commands for tables, tasks, code, Mermaid diagrams and KaTeX math
- Document templates, an outline rail and a print stylesheet
- Image attachments stored beside the database

**Reviewing**

- Editing, Suggesting and Viewing modes, gated by role
- Margin comments with `@user` and `@team` mentions
- Review requests and approvals with staleness detection
- Version history with named versions, diffs and restore
- Notification inbox, email over SMTP and signed webhooks

</td>
<td valign="top" width="50%">

**Organizing**

- Personal and team spaces with nested folders, tags and full-text search
- `[[wiki-links]]` between documents, with backlinks
- Share links with role, expiry, use limit and password

**Integrating**

- MCP over HTTP at `/mcp` and a `paraph mcp` stdio bridge, with scoped tokens
- Two-way `paraph git-sync` between documents and a Git repository
- Export as Markdown, CriticMarkup or a `.zip` review bundle
- OIDC sign-in with group allowlists and team sync, plus a local admin
- Prometheus metrics, audit log, and `backup` and `restore` across databases

</td>
</tr>
</table>

## How it compares

| | Paraph | HedgeDoc | Outline | Google Docs | GitHub PRs |
| :--- | :---: | :---: | :---: | :---: | :---: |
| Self-hosted | Single binary | Node.js app | Node.js, PostgreSQL, Redis | No | Enterprise Server only |
| Real-time co-editing | Loro CRDT | OT | Yjs CRDT | OT | No |
| Lossless rich and raw Markdown | Yes | Source and preview | Import and export | No | Source only |
| Suggesting mode with redlines | Yes | No | No | Yes | Line suggestions |
| AI agents propose redlines over MCP | Yes | No | No | No | No |
| Approvals that go stale on edit | Yes | No | No | Workspace plans | Optional branch rule |

As of December 2026. Corrections are welcome.

## Documentation

- [Self-hosting](docs/self-hosting.md): Compose, systemd, reverse proxies, configuration, metrics, backup and restore
- [Authentication](docs/authentication.md): OIDC, the local administrator, sessions and share links
- [MCP and AI agents](docs/mcp-agents.md): `/mcp`, `paraph mcp`, scoped tokens and Suggest-only agents
- [Git sync](docs/git-sync.md): layout, manifest, conflicts and scheduling
- [Architecture](docs/architecture.md): Rust server, shared WASM core, Loro CRDT and storage

Every setting in [`config.sample.toml`](config.sample.toml) can be overridden with a `PARAPH__SECTION__KEY` environment variable. Run `paraph --help` for the CLI (`serve`, `mcp`, `backup`, `restore`, `export-all`, `git-sync`).

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers the dev shell, `just check` and the contribution guidelines. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

Paraph is free software under the [GNU Affero General Public License v3.0](LICENSE). If you run a modified version as a network service, the AGPL requires you to offer its source to that service's users.

`packages/loro-prosemirror` is a fork of [loro-dev/loro-prosemirror](https://github.com/loro-dev/loro-prosemirror) under its [MIT license](packages/loro-prosemirror/LICENSE). Bundled fonts are under the SIL Open Font License ([notice](web/public/fonts/OFL-NOTICE.txt)).
