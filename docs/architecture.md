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

## Repository layout

| Path | Contents |
| :--- | :--- |
| `crates/paraph-core` | Document schema, GFM projection, Suggest validation, Accept/Reject resolution, Markdown diffing, approval staleness. Builds as a native `rlib` and as `wasm32-unknown-unknown`. |
| `crates/paraph-server` | The `paraph` binary: HTTP and WebSocket server, storage, auth, MCP, CLI commands. |
| `packages/loro-prosemirror` | Owned fork of [`loro-prosemirror`](https://github.com/loro-dev/loro-prosemirror) 0.4.4 (MIT). Binds ProseMirror to the Loro document and loads `paraph-core` WASM. |
| `web` | Vue 3 single-page app. `vite build` writes `web/dist`, which `rust-embed` compiles into the binary. |
| `mobile` | Capacitor iOS shell around the web app. |
| `deploy` | Compose templates, systemd unit, Caddyfile, build helper scripts. |
| `scripts` | End-to-end verification suites run by `just check`. |

## One schema, two runtimes

`paraph-core` defines a GFM-isomorphic ProseMirror schema mapped onto Loro containers (`LoroMap`, `LoroList`, `LoroText`). The same code runs in two places:

- In the browser, through `wasm-bindgen`, for Markdown projection, raw Markdown edits, and local Suggest checks.
- On the server, natively, for validation, export, search indexing, and approval checks.

Because both sides run the same function, a document the browser accepts is a document the server accepts, and Markdown export matches what the editor shows.

## CRDT and rooms

Documents are [Loro](https://loro.dev) 1.18.0 CRDTs. Each open document has a room actor in the server that:

1. Receives binary Loro updates over `GET /api/v1/docs/{id}/ws`.
2. Checks the sender's role per frame. Updates from `Suggest` peers are applied to a shadow fork first and run through `validate_suggest_update`. An update that deletes baseline text, inserts unmarked text, strips another author's marks, or forges an Accept or Reject is rejected before it reaches other peers.
3. Broadcasts accepted updates and presence (cursors, selections) to other peers.
4. Buffers updates in a write-behind WAL flushed every 250 ms or 64 KiB, and compacts the WAL into a snapshot after 200 updates or 5 minutes. Large histories are trimmed with Loro shallow snapshots.
5. Unloads from memory after 5 minutes without peers.

All of these limits are configurable under `[server]` and `[crdt]` in [`config.sample.toml`](../config.sample.toml).

## Suggestions, comments, and approvals

- **Suggestions** are Loro text marks (`suggestionInsert`, `suggestionDelete`, `suggestionFormat`) and block attributes (`suggestionBlock`) carrying an author id. Nested suggestions record their parent. Accept and Reject are resolved by `paraph-core` and require the `Edit` role.
- **Comments** anchor to Loro stable cursors, so threads stay attached while surrounding text moves. A thread whose text is deleted is marked orphaned rather than lost.
- **Approvals** store the approved ProseMirror projection and a SHA-256 attestation over the Loro frontiers. When approvals are read, `check_approval_staleness` compares that projection with the current document and reports `Fresh` or `Outdated { edit_count }`.

## Markdown round trips

Rich mode edits the Loro document through ProseMirror. Markdown mode edits the projected GFM source in CodeMirror 6. A Markdown edit is diffed block by block against the current projection and applied as the smallest set of Loro operations, so untouched blocks keep their comment anchors and open suggestions. In Suggesting mode the same diff is applied as suggestion marks instead of direct edits.

Exports use the same projection:

- `document.md`: the accepted baseline.
- `document.critic.md`: open suggestions and comments as [CriticMarkup](https://github.com/CriticMarkup/CriticMarkup-toolkit).
- `document.loro`: the full CRDT snapshot.

`GET /api/v1/docs/{id}/export?format=md|critic|zip` downloads these. The `zip` bundle also carries attachments.

## Storage

`sqlx` drives both backends behind one store layer with parallel migrations:

- **SQLite** in WAL mode with FTS5 full-text search. Suited to one host and small teams.
- **PostgreSQL** 15 or newer, with `tsvector` search.

Attachments are stored on the filesystem under `storage.data_dir`. `paraph backup` captures database rows and attachments in one portable `.tar.zst`, and `paraph restore` loads it into either backend.

## Process model

Paraph runs as a single stateful process. Rooms live in memory, so there is no horizontal scaling across nodes. `paraph git-sync` writes the database directly and takes an exclusive lock that a running `paraph serve` holds shared, so the two never write at once.
