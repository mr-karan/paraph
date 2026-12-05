# Paraph design record

Git history holds the full pre-v0.1 specification (`git log -p -- docs/spec.md`). What shipped is stated by the code and held by its tests (`crates/*/tests`, `scripts/verify-*.mjs`). This file keeps only what they cannot state: the reasons behind the main decisions, the non-goals, and the promised behavior that is not built.

## Decisions

- **The Loro tree is the document; Markdown is a projection of it.** A document is a Loro container tree held to a ProseMirror schema that maps one-to-one onto CommonMark and GFM. Storing raw Markdown in one `LoroText` was rejected: concurrent edits interleave delimiters and break table pipes, and every remote keystroke forces a re-parse that discards node identity, IME state, comment anchors and suggestion marks. The cost is accepted: anything that cannot serialize to GFM (callouts, font or color spans, raw HTML) stays out of the schema.
- **Loro, not Yjs.** One Rust implementation compiles to the native server and to browser WASM, so the two sides cannot disagree on encoding or merge results, and `paraph-core` runs the same Suggest validation, resolution and Markdown diff on both. `loro-prosemirror` is young upstream, so the binding is an owned fork in `packages/loro-prosemirror`.
- **Each suggestion has its own mark key, and suggestion marks never expand.** Peritext keeps one value per key on a span, so overlapping suggestions under a shared key would overwrite each other. The expand rule is shared by every peer, so an expanding insertion mark would absorb text another author types at its edge.
- **Never `checkout()` a live room document.** `LoroDoc::clone()` shares state, so a checkout through any handle detaches the room for every peer and imports stop advancing it. Read history from a `fork()` or from the stored version projections.
- **Versions are full projections, not positions in the operation log.** Each `doc_versions` row carries that version's ProseMirror JSON and Markdown, so history, diff and restore keep working after shallow compaction discards old operations.
- **Compaction and restore bump an epoch.** A shallow snapshot cannot exchange incremental updates with a peer older than its cutoff, and edits made before a version restore would merge into text their author never saw. `snapshot_epoch` and `restore_epoch` let the server recognize such a client: one without local edits gets a full reset, one with unpushed edits is told to rescue them instead of being merged.
- **Sign-off attests; it does not lock.** An approval records what a reviewer saw and never freezes the text. A later edit makes it outdated instead of being blocked.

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
