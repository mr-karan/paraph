# Paraph design record

Git history holds the full pre-v0.1 specification (`git log -p -- docs/spec.md`). What shipped is stated by the code and held by its tests (`crates/*/tests`, `scripts/verify-*.mjs`). This file keeps only what they cannot state: the reasons behind the main decisions, the non-goals, and the promised behavior that is not built.

## Decisions

- **The Loro tree is the document; Markdown is a projection of it.** A document is a Loro container tree held to a ProseMirror schema for the Markdown dialect below. Storing raw Markdown in one `LoroText` was rejected: concurrent edits interleave delimiters and break table pipes, and every remote keystroke forces a re-parse that discards node identity, IME state, comment anchors and suggestion marks. The cost is accepted: anything that cannot serialize to GFM (callouts, font or color spans, raw HTML) stays out of the schema.
- **Loro, not Yjs.** One Rust implementation compiles to the native server and to browser WASM, so the two sides cannot disagree on encoding or merge results, and `paraph-core` runs the same Suggest validation, resolution and Markdown diff on both. `loro-prosemirror` is young upstream, so the binding is an owned fork in `packages/loro-prosemirror`.
- **Each suggestion has its own mark key, and suggestion marks never expand.** Peritext keeps one value per key on a span, so overlapping suggestions under a shared key would overwrite each other. The expand rule is shared by every peer, so an expanding insertion mark would absorb text another author types at its edge.
- **Never `checkout()` a live room document.** `LoroDoc::clone()` shares state, so a checkout through any handle detaches the room for every peer and imports stop advancing it. Read history from a `fork()` or from the stored version projections.
- **Versions are full projections, not positions in the operation log.** Each `doc_versions` row carries that version's ProseMirror JSON and Markdown, so history, diff and restore keep working after shallow compaction discards old operations.
- **Compaction and restore bump an epoch.** A shallow snapshot cannot exchange incremental updates with a peer older than its cutoff, and edits made before a version restore would merge into text their author never saw. `snapshot_epoch` and `restore_epoch` let the server recognize such a client: one without local edits gets a full reset, one with unpushed edits is told to rescue them instead of being merged.
- **Sign-off attests; it does not lock.** An approval records what a reviewer saw and never freezes the text. A later edit makes it outdated instead of being blocked.

## Markdown dialect

Paraph reads CommonMark with tables, strikethrough, task lists and GFM footnotes. The shared parser handles headings, paragraphs, quotes, horizontal rules, fenced and indented code, lists, hard and soft breaks, links, images, bold, italic and inline code. Export normalizes whitespace, escapes, code fences, heading syntax, list markers and reference links. A table-cell line break uses `<br>`. Fenced `math` and `mermaid` blocks keep their source. `[[slug]]` is Paraph's wiki-link syntax.

- A text link keeps its destination and optional title. An image keeps its source, plain alt text, title and any enclosing link destination and title. This includes relative paths, fragments, queries, reference links and README badges. Reference definitions are expanded into inline links. Unused definitions are omitted.
- Only HTTP, HTTPS and mailto text links can become browser anchors. Relative paths, fragments and custom schemes are inert, with the destination shown in Rich mode. Only Paraph attachment images with a UUID are fetched. Other images and badge links are displayed as text. Protocol-relative URLs, ambiguous relative paths with backslashes, script and data URLs, file, blob, filesystem, about, view-source, jar and intent destinations are blocked. A blocked destination leaves the label or alt text.
- A footnote has a labelled inline reference and a separate definition containing ordinary editable blocks. Subsequent paragraphs use four spaces of indentation. References without a definition are literal text under GFM rules. An ordered task list keeps the start number and checkbox state. Subsequent numbers are sequential. Mixed task and ordinary items form adjacent lists.
- Raw HTML is escaped as text, apart from table-cell breaks. YAML and TOML front matter are interpreted as body Markdown. Git sync handles its own YAML header separately, using document identity, slug, title and tags, with folder placement determined by the path. Extra metadata is not imported. Inline formatting surrounding an image or footnote reference is dropped except for an image link. Dollar-delimited TeX is ordinary Markdown.
- The Markdown editor reports lossy conversions. Creation returns a top-level `warnings` array, revision imports include `data.warnings`, MCP edits include `warnings` in their structured result, and git-sync reports warnings by path. These cover front matter, raw HTML, blocked destinations, unused definitions, empty links, dollar-delimited math and unsupported inline formatting. CriticMarkup is a review export. Formatting notes include the previous and proposed values.

## Review and recovery

Only document sockets with `schema=2` join a room. The server upgrades an older socket only to send `ERR_EPOCH_STALE` and close it. This opens the old editor’s recovery banner without accepting any writes. Copy edits before reloading the editor. Stored snapshots need no migration.

The revision identifier `frontiersHash` is the lowercase hex SHA-256 of Loro’s encoded operation frontiers. `GET /api/v1/docs/{id}/approvals` includes it. An approval must send the revision the reviewer read as `expectedFrontiersHash` to `POST /api/v1/docs/{id}/approvals`. Missing and stale hashes return HTTP 409 with `FRONTIERS_CONFLICT`. Requesting changes needs no hash. The approval diff accepts the same precondition as a query parameter. The editor invalidates visible comparisons on every change.

Each open suggestion returned by `GET /api/v1/docs/{id}/suggestions` has a `revision` covering the marked characters, formatting, block trees, anchor, conflicts and nested proposals. Unrelated edits leave it unchanged. Editors send `POST /api/v1/docs/{id}/suggestions/resolve` while connected.

- For `action` equal to `accept` or `reject`, include `suggestionId` and its reviewed `revision`. A changed or already decided proposal returns HTTP 409 with `SUGGESTION_CONFLICT`.
- For `accept_all` or `reject_all`, include `suggestions`, an array of reviewed `{id, revision}` pairs. The room skips new, changed and conflicting proposals. If another reviewer already decided all the submitted IDs, the request returns a conflict.
- A successful change returns a `decisionId`. The same reviewer can send `{"action":"undo","decisionId":"…"}` and use the new ID to redo it. The room transforms the inverse over later edits and refuses ambiguous overlaps. It retains 32 decisions across reviewers until a version restore or room eviction.

The room saves decisions before broadcasting them. Shutdown retries failed saves within its ten-second deadline.

Live writes and restore broadcasts use sync subtype 4 with big-endian 64-bit snapshot and restore epochs followed by Loro updates. Older Step2 and Update writes imply restore epoch zero. The room checks both epochs before applying changes. Normal edits reach peers immediately. Sync subtype 5 carries the committed version vector after a batch or snapshot succeeds. Bit 2 of the Step1 flags marks a durable vector. Sending a frame alone leaves edits pending. A Markdown revision import waits for persistence, and an unconfirmed response means callers should check the document before retrying.

A clean tab reloads under the new account after sign-in. The tab keeps pending edits available to copy on an account switch, lost write access, stale epoch or rejected write. It stops reconnecting that replica. Leaving with a Markdown draft requires confirmation. Forced resets preserve the exact draft in the recovery banner.

## Non-goals

- A wiki or knowledge base. Folders and wiki-links organize documents; there is no permission inheritance, graph view or database.
- Page layout. No pagination, per-span fonts or colors, or multi-column blocks. No DOCX or PDF import or export; printing uses the browser print stylesheet.
- Hosted Git integration. The operator runs `paraph git-sync`; there are no branch or pull-request webhooks.
- End-to-end encryption. The server must read updates to validate Suggest edits, compact, index and project Markdown.
- An offline library. Offline support covers a tab that is already open.
- SAML (bridge it through an OIDC provider), SCIM, KMS or Vault envelope encryption, DLP scanning, watermarking, and access control below the document level.

## Not built yet

- **Retention.** Purge trashed documents after `retention.trash_days` (default 30) and audit-log rows after `retention.audit_days` (default 365, 0 keeps them). Today trash is kept until restored and the audit log only grows.
- **Review shortcuts.** Switch Editing, Suggesting and Viewing with `Mod-Alt-1`, `2`, `3`; step through suggestions and comments with `Alt-J` and `Alt-K`; accept or reject the focused suggestion with `Alt-Enter` and `Alt-Backspace`; open version history with `Mod-Alt-H`.
- **Re-applying offline edits.** A tab that reconnects with unpushed edits after a compaction, a restore or a lost write role can save them as a new document or copy them as Markdown. The planned third choice replays them onto the current document by diffing the tab's Markdown against the server baseline with `apply_raw_markdown_edit`.
