# MCP and AI agents

Paraph has a built-in [Model Context Protocol](https://modelcontextprotocol.io) server. Agents read documents, propose changes as tracked suggestions, reply to comments, and request review through the same permission checks as people. A suggestion from an agent shows up in the margin with the agent's name, and a human accepts or rejects it.

## Endpoints

| Transport | How to connect |
| :--- | :--- |
| Streamable HTTP | `POST https://docs.example.com/mcp` with `Authorization: Bearer <token>` |
| stdio | `paraph mcp`, a bridge that forwards JSON-RPC lines from stdin to `/mcp` |

The server speaks MCP protocol versions `2025-03-26` and `2024-11-05`.

## Create a token

Open **API & MCP** at `/settings/tokens` and create a token. Each token has:

- **Role ceiling**: `View`, `Comment`, `Suggest`, `Edit`, or `Owner`. The agent acts with the lower of this ceiling and your own role on each document. A `Suggest` token can never write directly, even on documents you own.
- **Scope**: all documents you can reach, one team, or one document.
- **Expiry**: 1 to 3650 days, or none.
- **Admin access**: only for instance administrators, with an `Owner` ceiling and full scope. It unlocks the user search and audit log tools.

Paraph shows the token once and stores only its hash. Revoke tokens at `/settings/tokens`. Administrators can list and revoke every token at `/admin`.

## Client setup

### Streamable HTTP

Any client that supports remote MCP servers with custom headers:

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

### stdio bridge

Install the `paraph` binary on the client machine. The bridge reads `PARAPH_URL` and `PARAPH_TOKEN`, or `--url` and `--token`. It appends `/mcp` to the URL when missing.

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

Keep tokens in your client's secret store or environment, not in a committed file.

## Tools

Each tool runs the same role checks as the matching action in the web app.

| Tool | Purpose |
| :--- | :--- |
| `docs_list` | Search documents by text, status, team, scope, or tag |
| `templates_list` | List document templates |
| `doc_read` | Read Markdown. `mode: "accepted"` (default) or `"critic"` for CriticMarkup with open suggestions and comments |
| `doc_outline` | Heading hierarchy |
| `doc_create` | Create a document from Markdown or a template |
| `doc_update_meta` | Change title or tags, or move to trash |
| `doc_edit_markdown` | Replace the whole body. `mode: "suggest"` needs `Suggest`, `mode: "edit"` needs `Edit` |
| `doc_patch_section` | Replace one section by `heading`, or one exact substring by `oldText`. Same modes as above |
| `suggestions_list` | Open suggestions with authors |
| `suggestion_resolve` | `accept`, `reject`, `accept_all`, or `reject_all`. Needs `Edit` |
| `comments_list`, `comment_create`, `comment_reply`, `comment_resolve` | Discussions, optionally attached to a suggestion |
| `versions_list`, `version_create`, `version_diff` | Named versions and diffs |
| `approvals_list`, `review_request`, `approval_submit` | Review Sign-Off |
| `doc_members_list`, `doc_member_upsert`, `doc_teams_list`, `doc_team_upsert` | Document access |
| `share_links_list`, `share_link_create` | Capability links |
| `teams_list` | Workspace teams |
| `users_search`, `audit_logs_list` | Instance administration. Need an admin token |

`tools/list` on a live server returns the exact input schema for each tool.

### Resources and prompts

- Resource `paraph://teams` and templates `paraph://docs/{id}`, `{id}/critic`, `{id}/outline`, `{id}/comments`, `{id}/suggestions`.
- Prompts `write_rfc`, `review_doc_as_suggestions`, `address_review_comments`, and `summarize_changes_since_approval`.

## Suggest-only agents

The safest setup gives an agent a `Suggest` token. The agent then sends Markdown, never CRDT operations, and the server builds the redline itself:

1. The server resolves the requested change (whole body, one section, or one substring) into new Markdown.
2. `paraph-core` diffs it block by block against the accepted baseline on a staged fork of the document and writes the difference as suggestion marks attributed to the token's actor. Baseline text is marked for deletion, never removed.
3. The staged result must stay within `server.max_doc_bytes`. Only then is it committed to the WAL and broadcast to open editors. On any error nothing changes.

A `Suggest` token cannot request `mode: "edit"` or resolve suggestions. Human peers in Suggesting mode, who send raw CRDT updates over the WebSocket, go through the stricter `validate_suggest_update` check described in [architecture.md](architecture.md#crdt-and-rooms).

Pass `expectedFrontiersHash` from a previous `doc_read` to `doc_edit_markdown` or `doc_patch_section` to make the write fail if someone edited the document in between.

When an agent proposes a suggestion with `doc_edit_markdown`, the owner, members with `Edit`, and requested reviewers get a notification. Accepting or rejecting is always a human `Edit` decision unless you give the agent an `Edit` token.

## Example session

An agent with a `Suggest` token reviewing an RFC:

```
docs_list          { "q": "RFC caching" }
doc_read           { "docId": "…", "mode": "critic" }
doc_patch_section  { "docId": "…", "heading": "Rollout", "newText": "…", "mode": "suggest" }
comment_create     { "docId": "…", "bodyMd": "Proposed a staged rollout.", "suggestionId": "…" }
```

The author sees the redline and the comment in the margin and accepts or rejects it.

## Limits and monitoring

- MCP requests share the HTTP listener and the same per-document authorization as the REST API.
- `paraph_mcp_requests_total` and `paraph_mcp_tool_calls_total` on `/metrics` count traffic. See [self-hosting.md](self-hosting.md#prometheus-metrics).
- Every write through MCP is recorded in the audit log with `via: mcp` and the token id.
