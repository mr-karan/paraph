# Architecture

Paraph is one Rust binary that serves the HTTP API, the real-time WebSocket rooms, the MCP endpoint, and the embedded web app. The browser and the server share one Rust crate for every rule that decides what a document may contain.

```
            browser (Vue 3 + Tiptap/ProseMirror + CodeMirror 6)
               |  loro-prosemirror binding  |  paraph-core (WASM)
               |                            |
     WebSocket (Loro updates)        REST /api/v1, /mcp
               |                            |
   +-----------v----------------------------v-----------+
   |  paraph serve (axum + tokio)                        |
   |  room actors | paraph-core (native) | auth, ACL     |
   |  WAL batcher + snapshot compaction                  |
   +---------------------------+-------------------------+
                               |
                  SQLite (WAL + FTS5) or PostgreSQL
                  attachments on the local filesystem
```

## One schema, two runtimes

`paraph-core` defines a GFM-isomorphic ProseMirror schema mapped onto Loro containers (`LoroMap`, `LoroList`, `LoroText`). The same code runs in two places:

- In the browser, through `wasm-bindgen`, for Markdown projection, raw Markdown edits, and local Suggest checks.
- On the server, natively, for validation, export, search indexing, and approval checks.

Because both sides run the same function, a document the browser accepts is a document the server accepts, and Markdown export matches what the editor shows.

## CRDT and rooms

Documents are [Loro](https://loro.dev) CRDTs. Each open document has a room actor in the server that:

1. Receives binary Loro updates over `GET /api/v1/docs/{id}/ws`.
2. Checks the sender's role per frame. Updates from `Suggest` peers are applied to a shadow fork first and run through `validate_suggest_update`. An update that deletes baseline text, inserts unmarked text, strips another author's marks, or forges an Accept or Reject is rejected before it reaches other peers.
3. Broadcasts accepted updates and presence (cursors, selections) to other peers.
4. Buffers updates in a write-behind WAL, tells each sender once its edits are committed, and compacts the WAL into a snapshot. Until that confirmation, closing the tab asks first, and a tab that is refused or reset keeps the edits so you can copy them. Large histories are trimmed with Loro shallow snapshots.
5. Unloads from memory once it has had no peers for a while.

The intervals and thresholds are set under `[server]` and `[crdt]` in [`config.sample.toml`](../config.sample.toml).

## Suggestions, comments, and approvals

- **Suggestions** are Loro text marks (`suggestionInsert`, `suggestionDelete`, `suggestionFormat`) and block attributes (`suggestionBlock`) carrying an author id. Nested suggestions record their parent. Accept and Reject run in the room on the server, require the `Edit` role, and name the revision the reviewer saw. The room refuses a decision on a suggestion that has changed since.
- **Comments** anchor to Loro stable cursors, so threads stay attached while surrounding text moves. A thread whose text is deleted is marked orphaned rather than lost.
- **Approvals** store the approved ProseMirror projection and a SHA-256 attestation over the Loro frontiers. The reviewer's browser sends the hash of the text it showed, and the server refuses the approval if the document has moved on. When approvals are read, `check_approval_staleness` compares that projection with the current document and reports `Fresh` or `Outdated { edit_count }`.

## Markdown round trips

Rich mode edits the Loro document through ProseMirror. Markdown mode edits the projected GFM source in CodeMirror 6. A Markdown edit is diffed block by block against the current projection and applied as the smallest set of Loro operations, so untouched blocks keep their comment anchors and open suggestions. In Suggesting mode the same diff is applied as suggestion marks instead of direct edits.

Exports use the same projection: the accepted baseline as Markdown, open suggestions and comments as [CriticMarkup](https://github.com/CriticMarkup/CriticMarkup-toolkit), or a `.zip` bundle that adds the full CRDT snapshot and attachments.

## Storage

`sqlx` drives both backends behind one store layer with parallel migrations:

- **SQLite** in WAL mode with FTS5 full-text search. Suited to one host and small teams.
- **PostgreSQL** 15 or newer, with `tsvector` search.

Attachments are stored on the filesystem under `storage.data_dir`. `paraph backup` captures database rows and attachments in one portable `.tar.zst`, and `paraph restore` loads it into either backend.

## Process model

Paraph runs as a single stateful process. Rooms live in memory, so there is no horizontal scaling across nodes. `paraph git-sync` writes the database directly and takes an exclusive lock that a running `paraph serve` holds shared, so the two never write at once.
