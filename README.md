<div align="center">

<a href="https://paraph.page"><img src="site/assets/paraph-mark.svg" alt="Paraph" width="64" height="64"></a>

# Paraph

**Collaborative Markdown docs on your server.**

Edit together in real time with suggesting mode, margin comments, approvals and version history.
Every document stays plain Markdown.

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
- **AI agents suggest, and people decide.** A built-in MCP server connects Claude, Cursor or any MCP client. With a `Suggest` token, the server turns each edit from an agent into a suggestion with the agent's name on it.
- **Approvals that show when they are outdated.** An approval records the version that the reviewer approved. If the document changes, Paraph marks the approval as outdated and shows the diff.
- **Rich text and Markdown source.** Both modes edit the same document. Comments and open suggestions stay in place when you switch.
- **One binary.** The Rust server includes the web app and runs on SQLite or PostgreSQL.

The [live demo](https://demo.paraph.page) signs you in as a guest with one click. It resets every hour.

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

Paraph listens on `127.0.0.1:8080`. Put a TLS reverse proxy in front. [`deploy/Caddyfile`](deploy/Caddyfile) works as is. For PostgreSQL, add `POSTGRES_PASSWORD` to `deploy/.env` and use [`docker-compose.postgres.yml`](deploy/docker-compose.postgres.yml).

The image is `ghcr.io/mr-karan/paraph`, for `linux/amd64` and `linux/arm64`. Release binaries for Linux (x86_64, arm64) and macOS (Apple silicon) are on the [releases page](https://github.com/mr-karan/paraph/releases/latest). The [self-hosting guide](docs/self-hosting.md) covers release binaries with systemd, reverse proxies, OIDC, metrics, and backup and restore.

To try it from source:

```sh
nix develop
just web-install && just release
PARAPH__AUTH__DEV_OPEN_ACCESS=true target/release/paraph serve
```

Then open <http://127.0.0.1:8080>. Development access skips sign-in and works only on a loopback address.

## AI agents and MCP

Paraph has a built-in [Model Context Protocol](https://modelcontextprotocol.io) server. An agent goes through the same permission checks as a person. Its edits show as suggestions in the margin, and a person accepts or rejects them.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/agent-cards-dark.png">
  <img src="docs/screenshots/agent-cards-light.png" alt="Three suggestion cards from the margin. Claude, an agent that acts for Maya Ferreira, suggests a replacement and explains it in a comment. Cursor, an agent that acts for Priya Nair, replies in the same thread. Priya Nair and Cursor each add a suggestion." width="335">
</picture>

### Connect a client

1. Open **API & MCP** at `/settings/tokens` and create a token. Set its role ceiling to `Suggest`.
2. Add Paraph to the config of your MCP client.

Streamable HTTP, for a client that supports remote MCP servers with custom headers:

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

stdio, with the `paraph` binary on the client machine as a bridge:

```json
{
  "mcpServers": {
    "paraph": {
      "command": "paraph",
      "args": ["mcp"],
      "env": {
        "PARAPH_URL": "https://docs.example.com",
        "PARAPH_TOKEN": "<scoped-token>"
      }
    }
  }
}
```

Keep the token in the secret store or the environment of your client, not in a committed file.

### What a token can do

- **Role ceiling:** `View`, `Comment`, `Suggest`, `Edit` or `Owner`. The agent acts with the lower of this ceiling and your own role on each document.
- **Scope:** all documents that you can reach, one team or one document.
- **Expiry:** 1 to 3650 days, or none.

With a `Suggest` token, the agent sends Markdown and the server records the difference as a suggestion. The original text stays in the document until a person decides.

A `Suggest` token cannot:

- change the document text directly, even on documents that you own
- accept or reject a suggestion, including its own
- approve a document. An approval needs an `Edit` or `Owner` token.

Paraph shows a token one time and stores only its hash. Each write through MCP goes to the audit log with `via: mcp` and the token id.

### Agent names

Each suggestion and comment from an agent shows the token's name and its owner, for example "Claude · via Maya Ferreira", with an agent label. You can see which agent wrote each change and who it acts for.

### Tools

| Group | Tools |
| :--- | :--- |
| Find | `docs_list`, `templates_list`, `teams_list` |
| Read | `doc_read`, `doc_outline` |
| Write | `doc_create`, `doc_update_meta`, `doc_edit_markdown`, `doc_patch_section` |
| Suggestions | `suggestions_list`, `suggestion_resolve` |
| Comments | `comments_list`, `comment_create`, `comment_reply`, `comment_resolve` |
| Versions | `versions_list`, `version_create`, `version_diff` |
| Review | `approvals_list`, `review_request`, `approval_submit` |
| Access | `doc_members_list`, `doc_member_upsert`, `doc_teams_list`, `doc_team_upsert`, `share_links_list`, `share_link_create` |
| Admin | `users_search`, `audit_logs_list` |

`doc_read` returns the accepted Markdown. In `critic` mode it returns CriticMarkup with the open suggestions and comments. `doc_edit_markdown` and `doc_patch_section` take `mode: "suggest"` or `mode: "edit"`. The server also has four prompts: `write_rfc`, `review_doc_as_suggestions`, `address_review_comments` and `summarize_changes_since_approval`.

### One review

An agent with a `Suggest` token reviews an RFC:

```
docs_list          { "q": "RFC caching" }
doc_read           { "docId": "…", "mode": "critic" }
doc_patch_section  { "docId": "…", "heading": "Rollout", "newText": "…", "mode": "suggest" }
comment_create     { "docId": "…", "bodyMd": "Proposed a staged rollout.", "suggestionId": "…" }
```

The author sees the suggestion and the comment in the margin, then accepts or rejects the suggestion.

### Several agents on one document

Several agents can work on one document, each with its own token. They coordinate through the document: each agent reads the open suggestions and comment threads from the other agents and from people.

| Who | Token | What it does |
| :--- | :--- | :--- |
| Drafting agent | `Edit` | Writes the first draft with `doc_create`. Asks people for review with `review_request`. |
| Review agent | `Suggest` | Reads with `doc_read` in `critic` mode. Suggests changes with `doc_patch_section`. |
| Reply agent | `Suggest` | Reads the threads with `comments_list`. Answers each one with `comment_reply`. |
| People | `Edit` or `Owner` | Accept or reject each suggestion. Approve the document. |

An agent sends `expectedFrontiersHash` from its last `doc_read` with an edit. If the document changed after that read, the edit fails, so one agent does not overwrite the work of another.

Paraph does not run or schedule agents. You run them in your own MCP clients.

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
- Share links with role, expiry, use limit and password

**Integrating**

- MCP over HTTP at `/mcp` and a `paraph mcp` stdio bridge, with scoped tokens
- Two-way `paraph git-sync` between documents and a Git repository (experimental)
- Export as Markdown, CriticMarkup or a `.zip` review bundle
- OIDC sign-in with group allowlists and team sync, plus a local admin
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
| Lossless rich and raw Markdown | Yes | Source and preview | Import and export | No | Source only |
| Suggesting mode with tracked changes | Yes | No | No | Yes | Line suggestions |
| AI agents suggest edits over MCP | Yes | No | No | No | No |
| Approvals that show as outdated after an edit | Yes | No | No | Workspace plans | Optional branch rule |

As of December 2026. Corrections are welcome.

## Documentation

- [Self-hosting](docs/self-hosting.md): Compose, systemd, reverse proxies, configuration, metrics, backup and restore
- [Authentication](docs/authentication.md): OIDC, the local administrator, sessions and share links
- [MCP and AI agents](docs/mcp-agents.md): `/mcp`, `paraph mcp`, scoped tokens and Suggest-only agents
- [Git sync](docs/git-sync.md): layout, manifest, conflicts and scheduling
- [Architecture](docs/architecture.md): Rust server, shared WASM core, Loro CRDT and storage

Every setting in [`config.sample.toml`](config.sample.toml) has a `PARAPH__SECTION__KEY` environment variable that overrides it. Run `paraph --help` for the CLI (`serve`, `mcp`, `backup`, `restore`, `export-all`, `git-sync`).

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers the dev shell, `just check` and the contribution guidelines. Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

Paraph is free software under the [GNU Affero General Public License v3.0](LICENSE). If you run a modified version as a network service, the AGPL requires you to offer its source to that service's users.

`packages/loro-prosemirror` is a fork of [loro-dev/loro-prosemirror](https://github.com/loro-dev/loro-prosemirror) under its [MIT license](packages/loro-prosemirror/LICENSE). Bundled fonts are under the SIL Open Font License ([notice](web/public/fonts/OFL-NOTICE.txt)).
