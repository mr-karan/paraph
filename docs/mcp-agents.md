# MCP and AI agents

Paraph has a built-in [Model Context Protocol](https://modelcontextprotocol.io) server. Agents read documents, propose changes as tracked suggestions, reply to comments, and request review within the document permissions of their token owner. People see the token’s name after “via” on suggestions, comments and replies, for example **Maya Ferreira via Claude**. Each token has its own identity across MCP and REST.

Version history, audit entries and notifications show which token acted. A live WebSocket connection authenticated with a token also uses its identity for presence. The owner retains authorship permissions, including withdrawal of their agents’ suggestions in Suggesting mode. Edits inside another author’s insertion form a child suggestion, including when both authors use the same account. Earlier writes retain their original attribution.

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
- **Admin access**: only for instance administrators, with an `Owner` ceiling and full scope. It unlocks the user search and audit log tools. The same token can also change users, teams, tokens and webhooks through the REST API, so do not give it to a client that only needs to read.

Paraph shows the token once. It stores a hash, and the first 16 characters so you can recognize the token in the list. Revoke tokens at `/settings/tokens`. Administrators can list and revoke every token at `/admin`.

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

Each tool checks the owner’s document access and the token’s scope and role ceiling. Review decisions also require the token owner to be a nominated reviewer.

| Tool | Purpose |
| :--- | :--- |
| `docs_list` | Search documents by text, status, team, folder, scope, or tag |
| `list_folders` | List personal and team folders |
| `get_backlinks` | List the documents that link to a document |
| `templates_list` | List document templates |
| `doc_read` | Read Markdown. `mode: "accepted"` (default) or `"critic"` for CriticMarkup with open suggestions and comments |
| `doc_outline` | Heading hierarchy |
| `doc_create` | Create a document from Markdown or a template, optionally in a folder |
| `doc_update_meta` | Change title or tags, or move to trash |
| `doc_edit_markdown` | Replace the whole body. `mode: "suggest"` needs `Suggest`, `mode: "edit"` needs `Edit` |
| `doc_patch_section` | Replace one section by `heading`, or one exact substring by `oldText`. Same modes as above |
| `suggestions_list` | Open suggestions with authors, IDs and proposal revisions |
| `suggestion_resolve` | Requires `Edit`. For `accept` or `reject`, pass `suggestionId` and `revision` from the reviewed item. For `accept_all` or `reject_all`, pass `suggestions` as an array of reviewed `{id, revision}` pairs |
| `comments_list`, `comment_create`, `comment_reply`, `comment_resolve` | Discussions, optionally attached to a suggestion |
| `versions_list`, `version_create`, `version_diff` | Named versions and diffs |
| `approvals_list`, `review_request` | List decisions or nominate reviewers |
| `approval_submit` | Submit a decision for the nominated account. For `approved`, supply `expectedFrontiersHash` from the reviewed `doc_read` result. Tokens require an `Edit` or `Owner` ceiling. The decision identifies the token and its owner. |
| `doc_members_list`, `doc_member_upsert`, `doc_teams_list`, `doc_team_upsert` | Document access |
| `share_links_list`, `share_link_create` | Capability links |
| `teams_list` | Workspace teams |
| `users_search`, `audit_logs_list` | Instance administration. Need an admin token |

An approval covers the entire document. A suggestion decision covers the proposal and its nested edits. Other typing can continue. After `FRONTIERS_CONFLICT` or `SUGGESTION_CONFLICT`, review the changed material before deciding again. A bulk decision leaves new or changed proposals open and reports them in `outcome.skipped`. Never retry by substituting a new hash or revision automatically.

A successful Markdown edit has been stored. If a response is lost, read the document before retrying.

`tools/list` on a live server returns the exact input schema for each tool.

### Resources and prompts

- Resource `paraph://teams` and templates `paraph://docs/{id}`, `{id}/critic`, `{id}/outline`, `{id}/comments`, `{id}/suggestions`.
- Prompts `write_rfc`, `review_doc_as_suggestions`, `address_review_comments`, and `summarize_changes_since_approval`.

## Suggest-only agents

The safest setup gives an agent a `Suggest` token. The agent then sends Markdown, never CRDT operations, and the server builds the redline itself:

1. The server resolves the requested change (whole body, one section, or one substring) into new Markdown.
2. `paraph-core` diffs it block by block against the accepted baseline on a staged fork of the document and writes the difference as suggestion marks attributed to the token's actor. Baseline text is marked for deletion, never removed.
3. The staged result must stay within `server.max_doc_bytes`. Only then is it committed to the WAL and broadcast to open editors. On any error nothing changes.

A `Suggest` token cannot request `mode: "edit"`, resolve suggestions or submit a review decision. Human peers in Suggesting mode, who send raw CRDT updates over the WebSocket, go through the stricter `validate_suggest_update` check described in [architecture.md](architecture.md#crdt-and-rooms).

Pass `expectedFrontiersHash` from a previous `doc_read` to `doc_edit_markdown` or `doc_patch_section` to make the write fail if someone edited the document in between.

When a token creates an open suggestion with `doc_edit_markdown` or `doc_patch_section`, the result includes `suggestionId`. The owner, direct members with `Edit`, and requested reviewers get a notification. Pass the ID to `comment_create` to start a thread on the change. Edits that create no open suggestion produce neither an ID nor a suggestion notification. Accepting or rejecting is always a human `Edit` decision unless you give the agent an `Edit` token.

## Example session

An agent with a `Suggest` token reviewing an RFC:

```
docs_list          { "q": "RFC caching" }
doc_read           { "docId": "…", "mode": "critic" }
doc_patch_section  { "docId": "…", "heading": "Rollout", "newText": "…", "mode": "suggest",
                     "expectedFrontiersHash": "<frontiersHash from doc_read>" }
comment_create     { "docId": "…", "bodyMd": "Proposed a staged rollout.", "suggestionId": "…" }
```

The author sees the redline and the comment in the margin and accepts or rejects it.

## Several agents on one document

Give each agent its own token. They coordinate through the document, where each one reads the open suggestions and comment threads from the others and from people.

| Who | Token | What it does |
| :--- | :--- | :--- |
| Drafting agent | `Edit` | Writes the first draft with `doc_create`. Asks people for review with `review_request`. |
| Review agent | `Suggest` | Reads with `doc_read` in `critic` mode. Suggests changes with `doc_patch_section`. |
| Reply agent | `Suggest` | Reads the threads with `comments_list`. Answers each one with `comment_reply`. |
| People | `Edit` or `Owner` | Accept or reject each suggestion. Approve the document. |

Paraph does not run or schedule agents. You run them in your own MCP clients.

## Limits and monitoring

- A request to `/mcp` can be up to 4 MiB. Use `doc_patch_section` for large documents.

- MCP requests share the HTTP listener and the same per-document authorization as the REST API.
- `paraph_mcp_requests_total` and `paraph_mcp_tool_calls_total` on `/metrics` count traffic. See [self-hosting.md](self-hosting.md#prometheus-metrics).
- Every write through MCP is recorded in the audit log with `via: mcp` and the token id.
