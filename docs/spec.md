# Product & Technical Specification: **Paraph**
**Self-Hostable Real-Time Collaborative Markdown Editor**

> This is the design specification written before and during the v0.1 build. It records the reasoning behind the architecture. For current behavior, configuration, and commands, read the [README](../README.md) and the guides in [`docs/`](.). Where the two disagree, the guides describe what ships.

---

## Executive Summary & Core Stack Decisions

**Paraph** is a self-hosted, single-binary collaborative document editor for small teams. It delivers the live co-editing, redlining ("Suggesting"), anchored commenting, quick link sharing, doc-level sign-off, and version-history workflow of Google Docs while keeping **CommonMark + GitHub Flavored Markdown (GFM)** as a first-class citizen. **Looking good is the top requirement:** the interface must feel calmer and better typeset than Google Docs, closer in craft to Linear, iA Writer, or Craft.

**Why "Paraph":** A *paraph* is the flourish drawn after a signature to mark a reviewed and signed-off document (historically preventing unapproved additions), and it shares the etymological root of *paragraph* ("written beside"). The CLI and server ship as a single binary named `paraph`.

| Decision Area | Decision | Short Rationale |
| :--- | :--- | :--- |
| **Deployment Topology** | Single Rust binary (`paraph`) embedding the SPA via `rust-embed`; release builds target glibc Linux (`x86_64`, `aarch64`) and macOS (`aarch64`) | Trivial `systemd` or single-container homelab deploy; zero Node or Redis runtime dependencies; `<256 MB` idle RAM. |
| **Toolchain & Environment** | Declarative `flake.nix` dev shell (Nix-managed) | Reproducible Rust + `wasm32-unknown-unknown` + Bun + SQLx/database tooling with zero global installs. |
| **Shared Domain Core** | `crates/paraph-core` compiled to native Rust (`rlib`) **and** browser WASM (`wasm-bindgen`) | Guarantees zero divergence between browser and server for `Suggest`-role rules, nested Accept/Reject, GFM projection, raw-Markdown diffing, and stale-approval checks. |
| **Backend Server** | `crates/paraph-server` (`axum`, `tokio`, `axum::extract::ws`) | Async room actors, sub-millisecond WebSocket broadcast, and bounded queues. |
| **Database** | `sqlx` supporting **PostgreSQL 15+** (production) and **SQLite** (WAL + FTS5, homelab/local) | Operator choice between external Postgres and zero-dependency single-file SQLite behind one tested repository layer. |
| **CRDT Engine** | **Loro `1.18.0`** (`loro = "=1.18.0"` on server, `loro-crdt@1.18.0` WASM in browser); fallback to `yrs` + `yjs` | Native Rust + WASM Fugue/Peritext CRDT with DAG `Frontiers`, stable `Cursor` anchors, `ExportMode::shallow_snapshot`, `StyleConfigMap`, and `EphemeralStore`. |
| **Editor & UI Surface** | **Tiptap v3 Headless Core** + **ProseMirror** + owned **`loro-prosemirror`** fork + **CodeMirror 6** inside **Vue 3** (`<script setup>`, TypeScript `strict`, Bun, Pinia, Tailwind, `shadcn-vue`/`reka-ui`) | Direct ProseMirror transaction control without proprietary extensions, paired with a calm editorial UI aligned with workspace coding standards. |
| **Canonical Format** | **Loro container tree (`LoroMap` / `LoroList` / `LoroText`)** constrained to a strict **GFM-isomorphic ProseMirror schema** | Preserves CRDT `OpId`s and `Cursor` anchors for suggestions and comments while guaranteeing lossless structural projection to and from GFM Markdown. |
| **Auth & Configuration** | **OIDC (`openidconnect` with PKCE `S256`)** + capability **Share Links** (SHA-256 hashed tokens); TOML config + `PARAPH__` env overrides | Clean integration with Authentik, Pocket ID, Keycloak, Authelia, Google, and Okta; auditable capability cookies (`__Host-paraph_*`). |

---

## 1. Users, Core Jobs, and v1 Non-Goals

### Target Users
1. **Small engineering, product, and operations teams (2 to 30 people)** writing RFCs, design docs, runbooks, incident postmortems, and blog drafts who want Google Docs review speed without giving up clean Markdown, typographic calm, or self-custody.
2. **External collaborators and guests** receiving a capability link (`View`, `Comment`, `Suggest`, or `Edit`) to review a draft in 5 seconds without creating an account unless required by the link creator.
3. **Homelab and solo operators** who want `docker compose up` (or a single static `paraph` binary + SQLite) behind Caddy or Traefik and their existing OIDC provider, using `<256 MB` idle RAM.

### Core Jobs-to-be-Done
- **Co-author live:** Multiple people write in the same document simultaneously with sub-50ms local echo, live cursors, and collaborator presence.
- **Propose changes safely:** Reviewers switch to *Suggesting* mode (or join via a `Suggest` link) so edits appear as author-colored insertions and strikethrough deletions that an editor can Accept or Reject individually or in bulk.
- **Discuss in context:** Anchor threaded comments with `@mentions` to exact text phrases that stay attached even while surrounding paragraphs are edited or reordered.
- **Share in two clicks:** Copy a role-scoped capability link with optional expiry or login requirement, with no nested folder ACL maze.
- **Sign off and audit:** Request formal doc-level sign-off from specific peers, detect stale approvals automatically when subsequent edits land, and inspect author-colored version diffs over time.
- **Move Markdown freely:** Paste, edit in raw Markdown source mode when desired without wiping untouched comments or suggestions, and export clean `.md` files that drop straight into Git.

### Explicit Non-Goals for v1
1. **Not a wiki or knowledge-base tree:** Documents live in personal and team scopes with tags, full-text search, nested folders for organization, and `[[slug]]` wiki-links with a backlinks list. Folders do not carry permissions: access always comes from document and team grants. No permission inheritance trees, graph views, or Notion-style databases.
2. **Not a layout or page-design tool:** Continuous editorial web-canvas flow (`680px` to `720px` reading measure), not paginated letter/A4 print layout, custom per-span fonts, arbitrary text colors, or multi-column blocks. Anything that cannot serialize cleanly to GFM is out of schema.
3. **No hosted Git integration:** `.md` import/export, CLI export, the HTTP API, and the operator-run `paraph git-sync` command (two-way sync between one scope and a Markdown work tree, see [`docs/git-sync.md`](git-sync.md)) cover Git workflows. There are no automatic branch or pull-request webhooks.
4. **No multi-node horizontal scaling:** A single stateful `paraph` server process owns active WebSocket rooms in memory. No Redis pub/sub or distributed room routing in v1.
5. **No DOCX or PDF layout import/export:** A clean browser print stylesheet handles PDF printing; native `.docx` tracked-changes conversion is out of scope.
6. **No E2EE (End-to-End Encryption):** `paraph-server` inspects CRDT updates for rolling compaction, full-text search indexing, Markdown projection, and cryptographic `Suggest`-role validation.
7. **No offline multi-doc dashboard:** Offline resilience covers an *already-open* browser tab surviving Wi-Fi drops or laptop sleep via IndexedDB (`paraph:doc:{docId}:{userId}`), not a full offline-first desktop or mobile library sync client.

---

## 2. User Experience (UX)

### 2.1 Editing Modes & Role Gating

Every open document exposes two orthogonal view controls in the top-right header:
1. **Interaction Mode Switcher:** `Editing` | `Suggesting` | `Viewing`
2. **Editor Surface Toggle:** `Rich` (WYSIWYG, default) | `Markdown` (CodeMirror 6 source view)

**How roles constrain modes:**
- **`Owner` / `Edit`:** Defaults to `Editing`. Can freely switch among `Editing`, `Suggesting`, and `Viewing`. Can toggle `Rich` <-> `Markdown` with full read/write diff sync.
- **`Suggest`:** Defaults to `Suggesting`. Can switch between `Suggesting` and `Viewing`. `Editing` is rendered disabled with tooltip *"You have Suggest access"*. The `Markdown` toggle opens in **read-only** source preview (with optional CriticMarkup preview toggle).
- **`Comment`:** Locked to `Viewing` mode, with text-selection commenting enabled.
- **`View`:** Locked to `Viewing` mode; read-only, comments visible (or toggleable), selection comment pill suppressed.

**What `Viewing` mode renders:**
`Viewing` hides unaccepted `suggestionInsert` spans and renders `suggestionDelete` spans as normal baseline text (without strikethrough) so readers read the **clean accepted baseline**, not noisy redlines. Reviewers in `Viewing` mode can toggle *"Show suggestions (N)"* in the view menu to inspect pending redlines without risking accidental keystrokes.

---

### 2.2 Suggestions UX in Detail

#### Visual Styling & Author Colors
- Each user (or anonymous capability-link session) is deterministically assigned one of **8 WCAG AA-compliant author palettes** (Emerald, Cobalt, Amber, Berry, Violet, Teal, Coral, Slate) in both light warm-paper and dark-ink themes. Each palette defines a foreground accent, a `12%` opacity background tint, and a solid remote-cursor flag color.
- **Suggested Insertion:** Text appears inline with a `12%` author-color background tint and a solid `2px` bottom underline in the author's color.
- **Suggested Deletion:** Text remains inline in `Editing` and `Suggesting` modes with a `2px` solid strikethrough in the author's color and muted `65%` text opacity.
- **Suggested Replacement (select + type over):** Rendered as `[deleted old text]` immediately followed by `[inserted new text]`, bound under a single `suggestionId` so one click accepts or rejects both halves atomically.
- **Suggested Formatting (e.g., bolding a phrase, changing Heading 3 -> Heading 2):** Text receives a dotted `2px` underline in the author's color; the gutter card reads `Format: Add Bold` or `Format: Heading 2`.

#### Right-Gutter Cards, Accept/Reject, and Bulk Actions
- Every distinct suggestion produces a **card in the right-hand gutter**, aligned vertically with its anchor line via a collision-avoiding 1D interval layout solver (if 4 suggestions occur on one line, clicking an inline span pulls its card directly adjacent to that anchor line and shifts neighboring cards smoothly above and below without overlapping).
- Remote cursor name flags render on an unobtrusive top rail or line-leading offset so cursor flags never occlude inline document words underneath.
- Card header: Author avatar + display name, relative timestamp, `[✓]` (Accept) and `[✕]` (Reject) buttons (enabled for `Owner`/`Edit`; a `Suggest` user sees `[✕ Withdraw]` only on *their own* unaccepted suggestions).
- Card body: Compact action summary (`Add: "before Q3"`, `Delete: "tentatively"`, `Replace: "Postgres 14" -> "Postgres 16"`) plus an inline **reply input** so reviewers can explain *why* they proposed an edit without opening a separate comment thread.
- **Accept All / Reject All:** When `open_suggestions > 0`, a calm review bar sits beneath the formatting toolbar for `Edit` and `Owner` users:
  `4 suggestions pending  ·  [↑] [↓]  ·  [✓ Accept all]  [✕ Reject all]`
  Clicking `Accept all` or `Reject all` executes inside **one single Loro transaction commit** via `paraph-core`, so a single `Mod-Z` cleanly reverses an accidental bulk accept or reject.

#### Suggestions Spanning Multiple Blocks
When a user in `Suggesting` mode:
- Selects from the middle of Paragraph 1 across a bullet list into Paragraph 3 and presses `Backspace` or pastes 2 new paragraphs; or
- Presses `Enter` in the middle of a paragraph to split it into two paragraphs; or
- Wraps 3 paragraphs in a blockquote or converts paragraphs into a bullet list:

**Behaviour:**
1. All inline marks and block-level `suggestionBlock` attributes generated by that user action share one **`suggestionId`** (`sug_<uuidv7>`).
2. Deleted whole blocks carry a `3px` left border with diagonal hatch/muted tint and strikethrough text; newly inserted blocks carry a `3px` solid author-colored left border. Paragraph splits render a subtle inline `↵` pilcrow badge in the author's color.
3. **One single gutter card** renders at the top of the affected range (`Replace 3 blocks` or `Split paragraph`), and hovering the card highlights the entire multi-block span. Accepting or rejecting resolves the entire multi-block operation atomically via `paraph-core`.

#### Suggestion Inside a Suggestion (Nested Edits)
Two distinct cases exist and are handled differently:
1. **Same author editing their own unaccepted suggestion:** Mutates the suggestion **in place**. If Alice suggests inserting `"deploy on Monday"` and immediately changes `"Monday"` to `"Tuesday"` (or backspaces the whole phrase), `paraph-core` updates Alice's existing suggestion `S1` directly with zero nested strikethrough clutter. If Alice backspaces every character of `S1`, `S1` vanishes automatically.
2. **Second author (`Bob`) suggesting inside `Alice`'s unaccepted insertion (`S1`):**
   - Suppose Alice suggested inserting `"ship on Tuesday"` (`S1`). Bob (in `Suggesting` mode) highlights `"Tuesday"` and types `"Thursday"`.
   - Inline rendering: `"ship on "` (Alice green underline) + `"Tuesday"` (Alice green underline + Bob blue strikethrough) + `"Thursday"` (Bob blue underline).
   - Gutter UI: Bob's card (`S2`, carrying `parentId = S1`) renders **indented directly beneath** Alice's card (`S1`) with a `↳ Edit on Alice's suggestion` connector.
   - **Deterministic 4-way resolution matrix (implemented identically in `paraph-core` for native Rust and WASM):**
     - **Accept `S2` (child) first:** Applies Bob's edit *into* `S1`. `"Tuesday"` is deleted from `LoroText`, `"Thursday"` swaps `suggestionInsert:S2` for `suggestionInsert:S1` (`parentId: null`), and `S1` now cleanly proposes `"ship on Thursday"`.
     - **Reject `S2` (child) first:** Unmarks `suggestionDelete:S2` on `"Tuesday"` and deletes `"Thursday"`. `S1` reverts cleanly to `"ship on Tuesday"`.
     - **Accept `S1` (parent) while `S2` is still open:** Unmarks `suggestionInsert:S1` across `"ship on Tuesday"` so it becomes committed baseline text, and updates `S2`'s metadata from `parentId: S1` to `parentId: null` so `S2` (`"Tuesday"` -> `"Thursday"`) promotes seamlessly to a standard top-level suggestion.
     - **Reject `S1` (parent) while `S2` is still open:** Because `S2` only existed inside `S1`'s proposed insertion, rejecting `S1` removes the entire inserted span (`"ship on "` + `"Tuesday"` + `"Thursday"`), marks `S2` `superseded`/`rejected`, and displays an undoable toast: *"Rejected suggestion and 1 nested edit · [Undo]"*.

---

### 2.3 Comment Thread Lifecycle

1. **Open:** Highlighting any non-empty text range in `Editing`, `Suggesting`, or `Viewing` (for roles >= `Comment`) pops a compact floating pill `[💬 Comment]` (or `Mod-Alt-M`). Clicking it creates an **unsaved draft card** in the right gutter and paints a temporary warm-amber highlight. Clicking away with an empty input discards the draft locally without hitting the server. Submitting persists `(start_cursor, end_cursor, quoted_text)` via REST and broadcasts `MsgDocEvent("comment.upserted")` live.
2. **Reply:** Any user with `Comment`+ access can append replies (supporting inline Markdown: bold, italic, code, links) inside the card. Focused threads expand; unfocused threads collapse middle replies (`Show 4 more replies`) when more than 3 messages exist.
   Editing or deleting a message also requires `Comment` or higher. The API preserves the first message of a thread. A request to delete it returns HTTP `400 CANNOT_DELETE_ROOT_MESSAGE`.
3. **Resolve:** Clicking `[✓ Resolve]` marks the thread `resolved`, removes the inline amber highlight, and animates the card out of the right gutter into the **Comment History Drawer** (`[💬 2 open · 9 resolved]` button in the header).
4. **Reopen:** Opening the Comment Drawer and clicking `[Reopen]` sets status back to `open`. If `LoroDoc::get_cursor_pos` resolves a non-empty surviving span in the live document, the highlight and gutter card reappear at its exact current coordinates. If the entire anchored text or its containing block was deleted while resolved, the thread reopens in an **"Unanchored / Document-level"** slot at the top of the gutter showing the preserved original quote (`> "quoted text"` · *Original text deleted*).
5. **`@mention`:** Typing `@` in a comment or suggestion reply opens an autocomplete popover listing current document collaborators first, followed by workspace OIDC users. Selecting a user inserts `@[Name](user:uuid)`. Submitting triggers an in-app notification badge and (when SMTP is configured) an email with a deep link (`/d/{slug}#thread-{id}`) that scrolls to and pulses the thread. `@mention` never silently escalates document ACLs: if the mentioned user lacks view permission, the composer prompts inline: `"@maya cannot view this doc: [Grant Comment access] [Send anyway]"`.

---

### 2.4 Approval Flow ("Request Review" & Sign-Off)

**Design stance:** Paraph provides a lightweight, cryptographically attested **Doc Sign-Off** workflow rather than a rigid workflow lock that blocks collaborators from typing.

**How Sign-Off differs from Accepting Suggestions:**

| Dimension | Accepting a Suggestion | Doc-Level Sign-Off (`Approve`) |
| :--- | :--- | :--- |
| **Granularity** | Phrase, mark, or multi-block span | Whole document at an immutable version snapshot |
| **Effect on content** | Mutates the CRDT document tree | Never mutates text; records an immutable attestation row |
| **Who performs it** | Document `Owner` or `Edit` authors | Nominated `Reviewers` (may hold `Comment`, `Suggest`, or `Edit` role) |
| **Staleness** | Once accepted, becomes baseline text | Shifts to **`Approved (outdated)`** if baseline or redline state changes afterward |

**Flow:**
1. An `Owner` or `Edit` user clicks `[Request review]` in the header and selects 1 to N reviewers (e.g., `@alex`, `@priya`). Document status updates from `Draft` -> `In Review (0/2)`.
2. Nominated reviewers see a sticky review bar: *"Maya requested your review · [✓ Approve] [△ Request changes]"*.
3. Clicking `[✓ Approve]` captures an immutable `approval` snapshot in `doc_versions` (storing `frontiers`, `version_vector`, `frontiers_hash`, `pm_json_zstd`, and `content_md_zstd`) and records `(doc_id, reviewer_id, status = 'approved', version_id, frontiers_hash, note)`. When all requested reviewers approve and `open_suggestions == 0`, the header badge flips to `✓ Approved (2/2)`.
4. If anyone subsequently edits the document or accepts/rejects a suggestion, prior approvals remain permanently recorded in history, while `paraph-core`'s staleness detector shifts the live header badge to `Approved (outdated · +4 edits)` with a one-click `[Diff since approval]` action.

---

### 2.5 Wireframes of Key Screens

#### Screen 1: Main Editor (Suggesting Mode, Aligned Gutter Cards, Review Banner)
```text
+------------------------------------------------------------------------------------+
| [≡]  RFC-012: Storage Engine  [In Review 1/2]     (A)(B)(+1) [Share] [🕒] [💬 3]  |
|------------------------------------------------------------------------------------|
| [B][I][S][`][🔗] | [H1][H2][•][1.][☑][⊞] || [Rich|MD]  Mode: [✎ Suggesting ▾]     |
|------------------------------------------------------------------------------------|
| ⚡ 3 suggestions pending · [↑][↓] · [✓ Accept all] [✕ Reject all]   ✓ Alex signed  |
+-------------------------------------------------------+----------------------------+
|                                                       |                            |
|  # RFC-012: Storage Engine                            |                            |
|                                                       |                            |
|  ## Summary                                           |  ┌──────────────────────┐  |
|  We will standardize on Postgres [-14-]{+16+} for     |  │ ● Bob · 2m ago [✓][✕]│  |
|  all primary homelab deployments==starting in Q3==.   |  │ Replace: "14" -> "16"│  |
|                                       ▲               |  │ ↳ Reply...           │  |
|                                   [Bob│]              |  └──────────────────────┘  |
|                                                       |  ┌──────────────────────┐  |
|  ## Failover Strategy           [Alice│]              |  │ 💬 Maya · 14m    [✓] │  |
|                                       ▼               |  │ > "starting in Q3"   │  |
|  {+Automated nightly backups use pg_dump and zstd.+}  |  │ Should @alex verify  │  |
|  {+↳ Restore drills run [-monthly-]{*weekly*}.+}      |  │ the Q2 migration?    │  |
|                                                       |  │ ──                   │  |
|                                                       |  │ Alex: Yes, on track. │  |
|                                                       |  └──────────────────────┘  |
|                                                       |  ┌──────────────────────┐  |
|                                                       |  │ ● Alice · 5m   [✓][✕]│  |
|                                                       |  │ Add paragraph        │  |
|                                                       |  │  ├─ ● Bob · 1m [✓][✕]│  |
|                                                       |  │  │  "monthly"->"weekly" │
|                                                       |  └──────────────────────┘  |
+-------------------------------------------------------+----------------------------+
  Legend: [-del-] strikethrough  {+ins+} underline  ==comment== amber highlight
```

#### Screen 2: Sharing Dialog (Over Translucent Blurred Document Canvas)
```text
+----------------------------------------------------------------------+
|  Share "RFC-012: Storage Engine"                                [✕]  |
|----------------------------------------------------------------------|
|  Invite people                                                       |
|  [ Add name or email...                          ] [Suggest ▾] [Add] |
|                                                                      |
|  People with access                                                  |
|  (M) Maya Lin (you)            maya@team.lan            Owner        |
|  (A) Alex Rivera               alex@team.lan           [Edit    ▾]   |
|  (B) Bob Chen                  bob@team.lan            [Suggest ▾]   |
|                                                                      |
|  ------------------------------------------------------------------  |
|  Share links                                       [+ New link]      |
|                                                                      |
|  🔗 External Reviewers       Role: [Suggest ▾]   Expires: [7 days ▾] |
|     [☑ Require OIDC sign-in] [📋 Copy link]               [Revoke]   |
|                                                                      |
|  🔗 Read-only Public Link    Role: [View    ▾]   Expires: [Never  ▾] |
|     [☐ Require OIDC sign-in] [📋 Copy link]               [Revoke]   |
+----------------------------------------------------------------------+
```

#### Screen 3: Version History & Author-Colored Diff View
```text
+------------------------------------------------------------------------------------+
| [← Back to Editor]   RFC-012: Storage Engine             [↺ Restore v8]            |
|                      Comparing v8 -> v7  [☑ Show diffs]  [Compare to current]      |
+-------------------------------------------------------+----------------------------+
|                                                       |  [All versions | ★ Named]  |
|  # RFC-012: Storage Engine                            |  [Name current version...] |
|                                                       |----------------------------|
|  ## Summary                                           |  ● v8 · Today, 16:20 (Cur) |
|  We will standardize on Postgres [-14-]{+16+} for     |    Maya, Bob (+12 / -4)    |
|  all primary homelab deployments starting in Q3.      |                            |
|                                                       |  ★ v7 · Today, 14:05       |
|  ## Failover Strategy                                 |    "Ready for review"      |
|  {+Automated nightly backups use pg_dump and zstd.+}  |    ✓ Approved by Alex      |
|                                                       |                            |
|  [-## Open Questions-]                                |  ○ v6 · Yesterday, 19:42   |
|  [-Should we support MySQL?-]                         |    Maya (+84 / -12)        |
|                                                       |                            |
|                                                       |  ▸ Yesterday (4 sessions)  |
|                                                       |  ● v1 · Nov 18 · Created   |
+-------------------------------------------------------+----------------------------+
```

#### Screen 4: Raw Markdown Coexistence Mode
```text
+------------------------------------------------------------------------------------+
| [≡]  RFC-012: Storage Engine                      [Rich | ● MD]  Mode: [Editing ▾] |
+------------------------------------------------------------------------------------+
|  1 │ # RFC-012: Storage Engine                                                     |
|  2 │                                                                               |
|  3 │ ## Summary                                                             [💬 1] |
|  4 │ We will standardize on Postgres 14 for all primary homelab                    |
|  5 │ deployments starting in Q3.                                            [✎ 1]  |
|  6 │                                                                               |
|  7 │ ## Failover Strategy                                                   [✎ 2]  |
|  8 │ ```rust                                                                       |
|  9 │ pub async fn run_backup(pool: &PgPool, out: &Path) -> Result<(), BackupError> |
| 10 │ ```                                                                           |
+------------------------------------------------------------------------------------+
```

#### Screen 5: Mobile Layout (`<768px` Viewport)
```text
+----------------------------------------+
| [←] RFC-012          (A)(B) [✎] [💬 3] |
|----------------------------------------|
| ## Summary                             |
| We will standardize on Postgres        |
| [-14-]{+16+} for all primary homelab   |
| deployments==starting in Q3==.         |
|                                        |
| +------------------------------------+ |  <-- Bottom sheet slides up on tap
| | ───                                | |      of inline suggestion or comment
| | ● Bob Chen · 2m ago       [1 of 3] | |
| | Replace "14" with "16"             | |
| |                                    | |
| | [  ✕ Reject  ]    [  ✓ Accept  ]   | |
| | [ Reply to Bob...                ] | |
| +------------------------------------+ |
| [↶][↷] | [H][•][☑][💬] | [Suggest ▾]   |  <-- Sticky bar above soft keyboard
+----------------------------------------+
```

---

### 2.6 Keyboard Shortcuts

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| **Switch to Editing / Suggesting / Viewing** | `⌘⌥1` / `⌘⌥2` / `⌘⌥3` | `Ctrl+Alt+1` / `2` / `3` |
| **Toggle Rich <-> Raw Markdown** | `⌘⇧M` | `Ctrl+Shift+M` |
| **Add Comment on selection** | `⌘⌥M` | `Ctrl+Alt+M` |
| **Submit Comment / Reply** | `⌘Enter` | `Ctrl+Enter` |
| **Jump to Next / Previous Suggestion or Comment** | `⌥J` / `⌥K` (or `]s` / `[s` unfocused) | `Alt+J` / `Alt+K` |
| **Accept / Reject focused Suggestion** | `⌥Enter` / `⌥Backspace` | `Alt+Enter` / `Alt+Backspace` |
| **Open Sharing Dialog** | `⌘⇧S` | `Ctrl+Shift+S` |
| **Open Version History** | `⌘⌥H` | `Ctrl+Alt+H` |
| **Slash Command Menu (Blocks)** | `/` at start of empty line | `/` at start of empty line |
| **Collaborative Undo / Redo (own changes only)** | `⌘Z` / `⌘⇧Z` | `Ctrl+Z` / `Ctrl+Y` |

### 2.7 Mobile Behaviour
- **Responsive breakpoint (`< 768px`):** The right gutter collapses completely so prose receives 100% viewport width (`16px` horizontal padding, `16px` minimum body font size to prevent iOS Safari focus zoom).
- **Tap-to-inspect bottom sheet:** Tapping any highlighted comment or suggestion span slides up a half-height swipeable bottom sheet with `< Prev | Next >` chevrons, full thread replies, and `44px` minimum touch targets for `[✓ Accept]` and `[✕ Reject]`.
- **Visual Viewport toolbar:** Using the browser `visualViewport` API, a compact formatting and mode bar (`Undo`, `Redo`, `Heading`, `List`, `Checklist`, `Comment`, `Mode`) docks flush above the software keyboard.
- **Selection conflict avoidance:** On touch devices (`pointer: coarse`), the floating `[💬 Comment]` selection pill is suppressed so it never collides with the native OS `Copy / Cut / Paste` callout; users tap `[💬]` in the sticky keyboard bar instead.

---

## 3. The Markdown Question

### 3.1 Canonical Format Decision
**Decision:** The **Loro CRDT document tree (`LoroMap` / `LoroList` / `LoroText` rooted at `"doc"`) constrained to a strict GFM-isomorphic ProseMirror schema** is the primary runtime and persistence source of truth. **GFM Markdown is a lossless structural projection** implemented in `paraph-core` (used identically for live source editing, clipboard copy/paste, server-side search indexing, HTTP/CLI export, and `.md` import), **not** a raw string stored in a single `LoroText`.

**Why not store raw Markdown characters directly in a single `LoroText`?**
If two collaborators concurrently edit raw Markdown syntax in a flat `LoroText`, inline delimiters corrupt (`**bold` interleaving with `_italic**`), GFM table pipe alignment breaks mid-keystroke, and every remote character forces WYSIWYG peers to re-parse the entire Markdown AST, destroying ProseMirror node identity, IME composition state, `Cursor` comment anchors, and inline suggestion marks.

**How Paraph guarantees 100% Markdown fidelity:**
`paraph-core` enforces **strict schema isomorphism** on both client and server. Every ProseMirror node and content mark in Paraph maps 1-to-1 with CommonMark + GFM:
- **Blocks:** `paragraph`, `heading` (`level` 1 to 6), `blockquote`, `bulletList`, `orderedList` (`start`), `listItem`, `taskList`, `taskItem` (`checked`), `codeBlock` (`language`, fenced ```` ```lang ````), `table`, `tableRow`, `tableHeader`, `tableCell` (`align`: `left` | `center` | `right` | `null`), `horizontalRule`, `image` (`src`, `alt`, `title`), and inline `hardBreak`.
- **Marks (content):** `bold`, `italic`, `strike`, `code`, `link` (`href`, `title`).
- **Marks & Attributes (collaboration metadata):** `suggestionInsert:<id>`, `suggestionDelete:<id>`, `suggestionFormat:<id>:<markType>`, and block attribute `suggestionBlock`.
No custom callout boxes, custom font sizes, arbitrary colored text, or raw HTML blocks are permitted in v1.

### 3.2 How WYSIWYG and Raw Markdown Editing Coexist

1. **In Rich (WYSIWYG) Mode:** Standard Markdown input rules (`# `, `> `, `- [ ] `, ```` ```rust ````, `**text**`, `~~strike~~`, `[label](url)`) transform syntax on the fly as you type. Copying puts both `text/html` and clean GFM `text/plain` on the clipboard; pasting `text/plain` Markdown parses through `paraph-core` WASM into validated ProseMirror slices.
2. **In Raw Markdown ("Source") Mode (`⌘⇧M`):**
   - Paraph never spins up a second `LoroText` container for source mode, avoiding split-brain divergence.
   - Switching to `Markdown` mounts **CodeMirror 6** populated by `paraph_core::project_markdown(&loro_doc, AcceptedBaseline)`, accompanied by line-gutter badges (`[💬 1]`, `[✎ 2]`) mapped from active comment `Cursor` offsets and pending suggestion spans.
   - **Syncing source edits back without wiping CRDT history:** Naive full-document replacement (`setContent(markdown)`) deletes and recreates every block and text container, destroying all Loro `OpId`s, pending suggestions, and `Cursor` comment anchors. Paraph forbids full-document replacement. When an `Edit` or `Owner` user edits in CodeMirror (debounced at `300ms` idle or flushed immediately on mode switch or blur), `paraph_core::apply_raw_markdown_edit` runs a **two-level AST + inline diff**:
     1. Parse the updated Markdown string via `pulldown-cmark` (GFM extensions enabled) into target block tree $D_{\text{new}}$.
     2. Read the current accepted baseline block tree $D_{\text{cur}}$ from `LoroDoc`, retaining each block's live `ContainerID` (`LoroMap` and child `LoroText`).
     3. **Level 1 (Block-level Myers diff over normalized structural hashes):** Unchanged blocks produce **zero** CRDT operations, keeping 100% of their original `ContainerID`s, character `OpId`s, suggestions, and comment anchors. Adjacent modified blocks of compatible type pair up for Level 2 instead of delete-and-reinsert.
     4. **Level 2 (Inline character and mark diff via `similar` Myers diff):** Inside each modified block's existing `LoroText` container, emit only the minimal `LoroText::insert`, `LoroText::delete`, `LoroText::mark`, and `LoroText::unmark` operations.
   - **Result:** Fixing a typo on line 4 in Raw Markdown leaves unchanged words on line 4 and every other block in the document with 100% of their Loro `OpId`s, `Cursor` comment anchors, and pending suggestions intact.
   - Incoming remote edits from Rich-mode collaborators re-project untouched blocks into CodeMirror via minimal CodeMirror `ChangeSpec` patches mapped around the local user's active cursor line.

### 3.3 What Happens to Suggestions & Comment Anchors on Round-Trips

| Scenario | Behavior for Suggestions | Behavior for Comment Anchors |
| :--- | :--- | :--- |
| **Live toggle Rich <-> Raw Markdown in-app** | Untouched blocks and untouched spans keep all suggestions intact. If an `Edit` user rewrites a phrase in Raw Markdown that overlapped an open suggestion, the inline diff overwrites the conflicted characters and marks that suggestion `superseded` (reversible via `Mod-Z`). `Suggest` users view Raw Markdown read-only (with optional CriticMarkup preview). | Untouched words keep exact Loro `Cursor` anchors. If every character inside a commented phrase is deleted in Raw Markdown, the comment transitions cleanly to `anchor_orphaned = true` (`> "quote"` · *Original text deleted*) rather than disappearing. |
| **Export -> Clean `.md` (Default)** | Exports the **accepted baseline**: committed text + unaccepted `suggestionDelete` spans are included; unaccepted `suggestionInsert` spans are omitted. Clean CommonMark/GFM ready for `git commit`. | Stripped from `.md` output so standard Markdown tooling stays clean. |
| **Export -> Review Bundle (`.zip` or CriticMarkup `.md`)** | CriticMarkup option serializes `{++insert++}`, `{--delete--}`, `{~~old~>new~~}`. `.zip` bundle writes `document.md` + `document.loro` (full Loro snapshot) + `threads.json` + `/attachments/*`. | `.zip` bundle preserves `threads.json` (`quoted_text`, `line`, `col`, `status`, `messages`); CriticMarkup option emits `{==highlighted text==}{>>Alice: comment<<}`. |
| **External `.md` imported over an existing doc ("Upload new revision")** | Runs through `paraph-core`'s two-level structural diff against the live `LoroDoc` (and can optionally apply every diff step *as* a grouped suggestion when imported in `Suggesting` mode). | Surviving paragraphs and phrases keep their exact Loro `Cursor` anchors; deleted sections transition affected threads to `anchor_orphaned = true`. |

---

## 4. Collaboration Model & Verified Loro 1.18.0 Primitives

### 4.1 CRDT Choice & Justification

**Decision:** **Loro `1.18.0`** (`loro = "=1.18.0"` native Rust crate on the server and in `paraph-core`, paired with `loro-crdt@1.18.0` WASM + owned `loro-prosemirror` fork in the browser).

**Why Rust + Loro wins for Paraph:**
1. **Single-implementation symmetry:** Unlike the earlier Go design (which paired JS `yjs` in the browser with a third-party Go port on the server and risked subtle wire/RLE parity bugs), Loro is written in Rust and compiles from the exact same `1.18.0` core to native `x86_64`/`aarch64` server code and `wasm32-unknown-unknown` browser code.
2. **Shared domain crate (`paraph-core`):** Compiling `paraph-core` against `loro = "=1.18.0"` for both native Rust and WASM means Suggest-mode transaction construction, server-side Suggest validation, nested 4-way Accept/Reject, GFM projection, and raw-Markdown diffing execute **the exact same Rust code** on client and server.
3. **First-class rich-text & DAG primitives:** Loro `1.18.0` combines Fugue (maximal non-interleaving sequence CRDT), Peritext rich-text marks (`StyleConfigMap`), compact causal-graph `Frontiers` time travel, `Cursor` relative anchors, `ExportMode::shallow_snapshot` history truncation, and `EphemeralStore` presence.
4. **Owned `loro-prosemirror` binding:** Because upstream `loro-prosemirror` is young (last upstream push `2026-08-22`), Paraph vendors/forks it directly in-repo (`packages/loro-prosemirror`) so we control colon-prefixed suggestion mark mapping, cross-container `Cursor` lookup, and table/list edge cases directly, backed by a hard Milestone 1 spike gate (Section 5.7).

---

### 4.2 Verified Loro 1.18.0 Primitives & Caveats

All four Loro `1.18.0` capabilities below have been verified against the `loro` `1.18.0` Rust (`docs.rs/loro/1.18.0`) and `loro-crdt@1.18.0` WASM (`loro.dev`) specifications. Every module in `paraph-core` and `paraph-server` must obey the exact signatures and caveats documented here.

#### 4.2.1 Version Checkout, Time Travel, `Frontiers` <-> `VersionVector`, Attribution & Detached-Mode Caveats

- **Exact Verified APIs:**
  - **Rust (`loro = "=1.18.0"`):**
    - `LoroDoc::state_frontiers(&self) -> Frontiers` (current materialized `DocState` causal tips) and `LoroDoc::oplog_frontiers(&self) -> Frontiers` (latest `OpLog` tips).
    - `LoroDoc::checkout(&self, frontiers: &Frontiers) -> LoroResult<()>` (moves `DocState` to `frontiers` and enters detached mode).
    - `LoroDoc::checkout_to_latest(&self)` and `LoroDoc::attach(&self)` (fast-forwards `DocState` back to `OpLog` tip and exits detached mode).
    - `LoroDoc::is_detached(&self) -> bool` and `LoroDoc::set_detached_editing(&self, enable: bool)`.
    - `LoroDoc::fork(&self) -> Self` and `LoroDoc::fork_at(&self, frontiers: &Frontiers) -> LoroResult<LoroDoc>`.
    - `Frontiers::encode(&self) -> Vec<u8>` / `Frontiers::decode(bytes: &[u8]) -> LoroResult<Frontiers>`.
    - `VersionVector::encode(&self) -> Vec<u8>` / `VersionVector::decode(bytes: &[u8]) -> LoroResult<VersionVector>`.
    - `LoroDoc::frontiers_to_vv(&self, frontiers: &Frontiers) -> Option<VersionVector>` (returns `None` if `frontiers` are absent or predate a shallow snapshot) and `LoroDoc::vv_to_frontiers(&self, vv: &VersionVector) -> Frontiers`.
    - Author/commit metadata: `LoroDoc::set_peer_id(&self, peer: PeerID) -> LoroResult<()>`, `LoroDoc::set_next_commit_message(&self, msg: &str)`, `LoroDoc::set_next_commit_timestamp(&self, timestamp: Timestamp)`, `LoroDoc::get_change(&self, id: ID) -> Option<ChangeMeta>`, and `LoroDoc::travel_change_ancestors(&self, ids: &[ID], f: &mut dyn FnMut(ChangeMeta) -> ControlFlow<()>) -> Result<(), ChangeTravelError>`.
  - **WASM (`loro-crdt@1.18.0`):**
    - `doc.frontiers()`, `doc.oplogFrontiers()`, `doc.checkout(frontiers)`, `doc.checkoutToLatest()`, `doc.attach()`, `doc.isDetached()`, `doc.fork()`, `doc.forkAt(frontiers)`, `doc.frontiersToVV(frontiers)`, `doc.vvToFrontiers(vv)`, `doc.setNextCommitMessage(jsonStr)`.

- **Critical Caveat 1 (`LoroDoc::clone()` vs `LoroDoc::fork()`):**
  In Rust `loro` `1.18.0`, `doc.clone()` only increments an internal `Arc` reference count pointing to the **exact same** underlying document state! Calling `checkout()` on a `.clone()` handle detaches the live `DocRoom` for every connected user.
  - **Mandatory Rule:** `paraph-server` **never** calls `checkout()` on a live `DocRoom`'s `LoroDoc` (nor on `doc.clone()`). Historical version inspection and diff computation run either:
    1. On an isolated `doc.fork_at(&target_frontiers)?` (or `LoroDoc::from_snapshot(&snapshot_bytes)` followed by `checkout(&target_frontiers)`) when full `OpLog` history covers `target_frontiers`, **or**
    2. Directly against the zstd-compressed `pm_json_zstd` + `authors_summary` stored on every `doc_versions` row (which works uniformly even after shallow snapshot compaction and takes `<1ms` without touching `OpLog` replay).

- **Critical Caveat 2 (Detached Read-Only Semantics):**
  While `doc.is_detached() == true`, mutations fail with `LoroError::EditWhenDetached`, and `doc.import(&bytes)` appends operations to `OpLog` *without* advancing `DocState`. Keeping live rooms permanently attached (`!doc.is_detached()`) eliminates this entire failure class on the hot sync path.

- **Critical Caveat 3 (Peer & Author Attribution Security):**
  Clients call `doc.setNextCommitMessage(JSON.stringify({ u: actorKey, n: displayName }))` before `doc.commit()`, enabling `travel_change_ancestors` to attribute historical `ChangeMeta` spans (`id.peer`, `timestamp`, `message()`) for author-colored version diffs. However, because an untrusted browser controls its local commit message and `PeerID`, `paraph-server` **never** trusts `ChangeMeta::message()` or `PeerID` for authorization; `doc_updates` records the server-authenticated `(actor_user_id, actor_link_id)` alongside every imported update batch, and `Suggest` validation checks authenticated `VerifiedActor` identity directly against structural deltas.

---

#### 4.2.2 Stable Cursors for Comment Anchors

- **Exact Verified APIs:**
  - **Rust (`loro = "=1.18.0"`):**
    - `LoroText::get_cursor(&self, pos: usize, side: Side) -> Option<Cursor>` (where `Side::Left = -1`, `Side::Middle = 0`, `Side::Right = 1`).
    - `Cursor::encode(&self) -> Vec<u8>` and `Cursor::decode(bytes: &[u8]) -> LoroResult<Cursor>`.
    - `Cursor::container_id(&self) -> ContainerID` (identifies the exact `LoroText` container in the document tree).
    - `LoroDoc::get_cursor_pos(&self, cursor: &Cursor) -> Result<PosQueryResult, CannotFindRelativePosition>` (and `try_get_cursor_pos`), returning `PosQueryResult { update: Option<Cursor>, current: AbsolutePosition { pos: usize, side: Side } }`.
  - **WASM (`loro-crdt@1.18.0`):**
    - `text.getCursor(pos, side)` (`side`: `-1 | 0 | 1`), `cursor.encode(): Uint8Array`, `Cursor.decode(bytes: Uint8Array): Cursor`, `cursor.containerId()`, `doc.getCursorPos(cursor): { offset: number; side: Side; update?: Cursor }`.

- **Exact Boundary Stickiness Rules (`Side::Right` vs `Side::Left`):**
  For a user selection spanning `[start, end)` (`start < end`) inside a `LoroText` container (or across two `LoroText` containers):
  1. **`start_cursor = start_text.get_cursor(start, Side::Right)` (`side = 1`):** Binds to the right/leading side of boundary `start` (attaching to the first character *inside* the commented phrase). Any text subsequently typed at index `start` (immediately **before** the phrase) lands to the left of `start_cursor` and **never expands** the comment highlight leftward.
  2. **`end_cursor = end_text.get_cursor(end, Side::Left)` (`side = -1`):** Binds to the left/trailing side of boundary `end` (attaching to the last character *inside* the commented phrase). Any text subsequently typed at index `end` (immediately **after** the phrase) lands to the right of `end_cursor` and **never expands** the comment highlight rightward.
  3. **Interior edits:** Any text inserted strictly at index `k` where `start < k < end` falls between `start_cursor` and `end_cursor`, naturally expanding the highlighted phrase as words are edited inside it.

- **Cross-Container `ContainerID` Resolution in `loro-prosemirror`:**
  In `loro-prosemirror`, each ProseMirror textblock (`paragraph`, `heading`, `codeBlock`, `tableCell`) owns a distinct `LoroText` with its own `ContainerID`. A comment highlighting from the end of Paragraph 1 into the start of Paragraph 2 stores `start_cursor` (pointing to Paragraph 1's `LoroText` `ContainerID`) and `end_cursor` (pointing to Paragraph 2's `LoroText` `ContainerID`).
  - Our forked `loro-prosemirror` maintains a bidirectional `Map<ContainerID, number>` mapping each mounted `LoroText` `ContainerID` to its current ProseMirror document start offset.
  - Resolving an open comment calls `doc.getCursorPos(startCursor)` and `doc.getCursorPos(endCursor)` and adds each container's ProseMirror base offset in $O(1)$ per endpoint ($O(C)$ total for $C$ open comments).
  - **Lazy Cursor Refresh (`PosQueryResult.update`):** When the exact `OpId` originally referenced by a `Cursor` has been deleted, `get_cursor_pos` shifts to the nearest surviving neighbor and populates `PosQueryResult.update: Some(new_cursor)`. Before executing a shallow snapshot compaction (Section 4.2.3), `paraph-server` resolves all non-orphaned `comments` rows and persists `new_cursor.encode()` whenever `update.is_some()`, ensuring surviving comment anchors remain valid across shallow history truncation.

- **Orphan Detection Rules:**
  A comment transitions to `anchor_orphaned = true` (moving gently to the top gutter slot with `> "quoted_text"` · *Original text deleted*) when any of three conditions holds:
  1. `start_cursor.container_id()` or `end_cursor.container_id()` is no longer reachable from the root `"doc"` `LoroMap` (for example, the containing paragraph block was deleted). If only one endpoint's block was deleted in a multi-block selection, the surviving block's slice `[start, block_end)` or `[block_start, end)` is clamped first; if both are unreachable, it orphans.
  2. Both endpoints resolve to the same or inverted ProseMirror document offset (`resolved_pm_start >= resolved_pm_end`) because every character in the commented range was deleted.
  3. `doc.get_cursor_pos(&cursor)` returns `Err(CannotFindRelativePosition)`.

---

#### 4.2.3 Shallow Snapshots (`ExportMode::shallow_snapshot(&Frontiers)`)

- **Exact Verified APIs:**
  - **Rust (`loro = "=1.18.0"`):**
    - `doc.export(ExportMode::shallow_snapshot(&cutoff_frontiers)) -> Result<Vec<u8>, LoroEncodeError>`.
    - `doc.is_shallow() -> bool`.
    - `doc.shallow_since_frontiers() -> Frontiers` and `doc.shallow_since_vv() -> ImVersionVector`.
  - **WASM (`loro-crdt@1.18.0`):**
    - `doc.export({ mode: "shallow-snapshot", frontiers })`, `doc.isShallow()`, `doc.shallowSinceFrontiers()`, `doc.shallowSinceVV()`.

- **Why We Use It:**
  Full Loro snapshots (`ExportMode::Snapshot`) retain the entire `OpLog` and Peritext/Fugue tombstones since document creation. On heavily edited long-lived documents (100k+ operations), unbounded `OpLog` growth inflates snapshot size and room load latency. When a document's compacted `snapshot_blob` exceeds `PARAPH__CRDT__SHALLOW_THRESHOLD_BYTES` (default `10 MiB`) during an idle room unload or admin maintenance job:
  1. `paraph-server` refreshes any `PosQueryResult.update` cursors on open `comments` rows.
  2. Captures an archival `doc_versions` entry (`pm_json_zstd` + `content_md_zstd`) if any unversioned tail exists.
  3. Exports `doc.export(ExportMode::shallow_snapshot(&doc.oplog_frontiers()))`, increments `doc_snapshots.snapshot_epoch += 1`, records `shallow_since_frontiers`, replaces `snapshot_blob`, and purges prior `doc_updates`.

- **Exact Trade-Off & Stale-Peer Reconciliation Protocol:**
  - **Trade-off:** A shallow-compacted `LoroDoc` **cannot** import incremental updates from, or export incremental diffs (`ExportMode::updates(&peer_vv)`) to, any peer whose `VersionVector` predates `doc.shallow_since_vv()`.
  - **How Paraph handles stale reconnecting peers without losing offline edits:**
    1. `MsgSync / SyncStep1` carries `(client_snapshot_epoch, client_restore_epoch, client_vv_bytes, has_unpushed_local_ops: bool)`.
    2. **Fast path (`client_snapshot_epoch == server_snapshot_epoch`):** Standard incremental `ExportMode::updates(&client_vv)` reconciles in both directions.
    3. **Clean stale client (`client_snapshot_epoch < server_snapshot_epoch` and `!has_unpushed_local_ops`):** Server replies with `MsgSync / FullReset(server_snapshot_epoch, server_restore_epoch, snapshot_blob)`. The browser replaces its IndexedDB cache (`paraph:doc:{docId}:{userId}`) and re-initializes `LoroDoc` transparently.
    4. **Dirty offline stale client (`client_snapshot_epoch < server_snapshot_epoch` and `has_unpushed_local_ops`):** Server sends `MsgAuthStatus(ERR_EPOCH_COMPACTED)` + latest accepted baseline Markdown/JSON. The browser keeps its offline `LoroDoc` frozen locally, runs `paraph-core` WASM to compute the exact diff between its local state and its last synced baseline, and presents a one-click banner: **`[Re-apply my offline edits on latest]`** (which replays minimal structural diff steps onto the fresh `server_snapshot_epoch` `LoroDoc`) or **`[Save as new doc]`**.
  - **Historical `doc_versions` stay 100% intact:** Every row in `doc_versions` stores self-contained `pm_json_zstd`, `content_md_zstd`, and `authors_summary`. Viewing any historical version from 2 years ago, diffing `v3 -> v42`, or restoring `v3` works forever with zero reliance on pruned `OpLog` segments.

---

#### 4.2.4 Per-Mark Expand Behavior & Nested/Overlapping Marks (`StyleConfigMap`)

- **Exact Verified APIs:**
  - **Rust (`loro = "=1.18.0"`):**
    - `loro::{StyleConfigMap, StyleConfig, ExpandType}` with variants `ExpandType::After`, `ExpandType::Before`, `ExpandType::Both`, `ExpandType::None`.
    - `LoroDoc::config_text_style(&self, text_style: StyleConfigMap)` and `LoroDoc::config_default_text_style(&self, style: Option<StyleConfig>)`.
    - `LoroText::mark(&self, range: Range<usize>, key: &str, value: impl Into<LoroValue>) -> LoroResult<()>` and `LoroText::unmark(&self, range: Range<usize>, key: &str) -> LoroResult<()>`.
  - **WASM (`loro-crdt@1.18.0`):**
    - `doc.configTextStyle({ ... })`, `text.mark({ start, end }, key, value)`, `text.unmark({ start, end }, key)`.

- **Exact `StyleConfigMap` Configuration (enforced identically by `paraph_core::schema::configure_loro_styles`):**

  | `LoroText` Style Key / Prefix | `ExpandType` in Loro | Rationale Across `Editing` vs `Suggesting` Modes |
  | :--- | :--- | :--- |
  | `"bold"`, `"italic"`, `"strike"` | `ExpandType::After` | Standard rich-text behavior: typing at the trailing edge of bold/italic/strikethrough text continues that formatting. |
  | `"code"`, `"link"` | `ExpandType::None` | Typing adjacent to an inline code span or hyperlink never accidentally extends the code pill or link target. |
  | `"suggestionInsert:<sugId>"` | `ExpandType::None` | **Critical:** `LoroDoc::config_text_style` is document-global, not per-peer. If `suggestionInsert` used `ExpandType::After`, an `Edit` user (or a *second* `Suggest` user Bob) typing right after Alice's `suggestionInsert:S1` would falsely auto-expand `S1` at the CRDT layer! Setting `ExpandType::None` guarantees zero accidental mark bleed. When Alice herself types contiguously in `Suggesting` mode within `5s`, `paraph-core`'s Suggest transaction builder explicitly calls `text.mark(pos..pos+len, "suggestionInsert:S1", attrs)`. |
  | `"suggestionDelete:<sugId>"` | `ExpandType::None` | Typing immediately before or after a suggested deletion in either `Editing` or `Suggesting` mode must never mark the newly typed characters as deleted. |
  | `"suggestionFormat:<sugId>:<markType>"` | `ExpandType::None` | Adjacent typing never inherits a pending formatting proposal unless explicitly included by the suggestor. |
  | Default fallback (`config_default_text_style`) | `Some(ExpandType::None)` | Guarantees every colon-suffixed dynamic key (`suggestionInsert:*`, `suggestionDelete:*`, `suggestionFormat:*`) deterministically resolves to `ExpandType::None` even if `StyleConfigMap` lookup misses an exact dynamic suffix. |

- **How Nested & Overlapping Marks Coexist Cleanly Without Key Collision:**
  In `LoroText` (Peritext), a single style key holds one `LoroValue` per character span. If Paraph stored all deletions under a bare key `"suggestionDelete"` or all format suggestions under `"suggestionFormat"`, two overlapping suggestions would overwrite one another via Last-Write-Wins!
  - **Colon-Scoped Keys:** Paraph keys every suggestion mark instance in `LoroText` with a unique colon-delimited identifier:
    - `suggestionInsert:<sugId>` -> `LoroValue::Map { id, authorId, authorName, createdAt, parentId }`
    - `suggestionDelete:<sugId>` -> `LoroValue::Map { id, authorId, authorName, createdAt, parentId }`
    - `suggestionFormat:<sugId>:<markType>` -> `LoroValue::Map { id, authorId, authorName, createdAt, parentId, op: "add" | "remove", markType, markAttrs }`
  - **ProseMirror MarkSpec Parity:** In ProseMirror, `suggestionInsert`, `suggestionDelete`, and `suggestionFormat` all declare **`excludes: ""`** and `inclusive: false` (with `storedMarks` managed explicitly by the Suggesting plugin).
  - **Concrete Coexistence Examples:**
    1. *Nested suggestion:* Alice suggests inserting `"ship on Tuesday"` -> marked `suggestionInsert:sug_01`. Bob suggests replacing `"Tuesday"` with `"Thursday"` -> `"Tuesday"` simultaneously holds **`suggestionInsert:sug_01`** AND **`suggestionDelete:sug_02`** (`parentId: "sug_01"`), while `"Thursday"` holds **`suggestionInsert:sug_02`** (`parentId: "sug_01"`). Zero key collision occurs in `LoroText::to_delta()`.
    2. *Overlapping format proposals:* Alice suggests bolding `"Postgres 16"` (`suggestionFormat:sug_03:bold`) while Bob suggests linking `"Postgres"` (`suggestionFormat:sug_04:link`). Both marks coexist independently on `"Postgres"` and can be accepted or rejected in any order.

---

### 4.3 Canonical ProseMirror <-> Loro Container Schema

Both `paraph-core` (Rust) and `packages/loro-prosemirror` (TypeScript) read and write the exact same container hierarchy inside `LoroDoc`:

```text
LoroDoc
 └── Root LoroMap ("doc")
      ├── "nodeName": "doc"
      ├── "attributes": LoroMap {}
      └── "children": LoroList [
            LoroMap {                                   // Block node (e.g., heading, paragraph)
              "nodeName": "paragraph",
              "attributes": LoroMap {
                "suggestionBlock": null | {             // Present only for structural block suggestions
                  "id": "sug_0193...",
                  "authorId": "user:uuid",
                  "authorName": "Alice",
                  "createdAt": 1763655000000,
                  "parentId": null,
                  "op": "insert" | "delete" | "split" | "join" | "attr",
                  "prevNodeName": "heading",            // Optional rollback state for Reject
                  "prevAttrs": { "level": 3 }
                }
              },
              "children": LoroList [
                LoroText ("We will standardize on...")  // Peritext inline text + colon-keyed marks
              ]
            }
          ]
```

- **Inline leaf nodes (`hardBreak`, `image`):** Stored inside a textblock's `"children"` `LoroList` as child `LoroMap` elements (`"nodeName": "hardBreak"` or `"image"`) interleaved between `LoroText` segments when present; standard textblocks without inline leaf nodes contain a single `LoroText` child at index `0`.

---

### 4.4 Offline Editing, Reconnect, Presence, and Collaborative Undo

- **Offline Editing & IndexedDB Persistence:**
  - While an open tab is active, incremental Loro updates and the current `snapshot_epoch` baseline are persisted locally in IndexedDB under **`paraph:doc:{docId}:{userId}`** (purged automatically on explicit sign-out).
  - **Strict Multi-Tab `PeerID` Rule:** Each open browser tab instantiates `new LoroDoc()` with a fresh CSPRNG 64-bit `PeerID` on load and **never** reuses a `PeerID` stored in IndexedDB across tabs (sharing a `PeerID` across two concurrent tabs violates CRDT causal uniqueness). IndexedDB updates from sibling tabs on the same origin coordinate via `BroadcastChannel("paraph:doc:" + docId)` or import cleanly as peer updates.
  - If connectivity drops, the header displays a calm status pill (`Offline · saved in browser`). On reconnect (exponential backoff with jitter, `500ms -> 8s`), `MsgSync` reconciles missing updates automatically.
  - **Offline Role-Downgrade / Hard-Restore Rescue:** If the user's access was revoked/downgraded to `View` or `restore_epoch` advanced while offline, `paraph-server` rejects the push with `MsgAuthStatus(ERR_WRITE_REVOKED | ERR_RESTORE_EPOCH)`. The browser freezes local offline state and offers **`[Save my offline edits as a new doc]`** or **`[Copy Markdown diff]`** before resetting to server head.
- **Ephemeral Presence (`EphemeralStore`):**
  - Uses Loro's timestamped LWW `EphemeralStore` (`30_000ms` TTL, max `20 Hz` / `50ms` client throttle) rather than mutating `LoroDoc`.
  - Each connection's entry stores `{ user: { id, name, colorIndex, avatarUrl }, role, mode, cursor: { anchor: Uint8Array | null, focus: Uint8Array | null }, activeThreadId }` where `anchor` and `focus` are binary Loro `Cursor::encode()` payloads so remote selection highlights stay pinned accurately during concurrent typing.
- **Collaborative Multi-User Undo (`loro::UndoManager` / `LoroUndoPlugin`):**
  - Configured with `merge_interval = 500` ms and `exclude_origin_prefixes = ["remote:", "sys:"]`.
  - Pressing `Mod-Z` rolls back **only** operations originated by the local tab session: Alice's `Mod-Z` never reverts Bob's concurrent typing in the same paragraph, and an Editor's `Mod-Z` immediately after clicking `Accept` or `Accept all` cleanly restores the exact suggestion marks and text.

---

## 5. Rust, Shared WASM Crate, and Frontend Architecture

### 5.1 Declarative Nix Dev Shell & Repository Layout

Nix manages all toolchains via a root `flake.nix` (never via global `cargo install`, `rustup`, or `npm -g`). Entering `nix develop` provides:
- Rust stable toolchain with `x86_64-unknown-linux-musl` (and `aarch64-unknown-linux-musl`) + `wasm32-unknown-unknown` targets, `clippy`, `rustfmt`
- `wasm-bindgen-cli` (pinned to the exact version of the `wasm-bindgen` crate in `Cargo.lock`) and `wasm-opt` (`binaryen`)
- `bun` (TypeScript package manager, bundler, and test runner)
- `sqlx-cli`, `postgresql_16` (for local ephemeral integration tests), `sqlite`, `just`, and `zstd`

```text
paraph/
├── flake.nix                         # Declarative Nix dev shell & static musl release package
├── Cargo.toml                        # Workspace: crates/paraph-core, crates/paraph-server
├── Justfile                          # Unified build, test, lint, wasm, and spike check recipes
├── config.sample.toml                # Documented operator configuration template
├── crates/
│   ├── paraph-core/                  # Shared Rust crate -> server rlib + browser WASM
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── schema.rs             # GFM-isomorphic PM <-> Loro schema & StyleConfigMap
│   │       ├── suggest.rs            # Suggest builder + shadow/fork delta validator
│   │       ├── resolution.rs         # Single, bulk, multi-block & 4-way nested Accept/Reject
│   │       ├── markdown.rs           # Lossless GFM projection + 2-level AST/inline diff
│   │       ├── approval.rs           # Stale-approval check & author-colored diff engine
│   │       └── wasm.rs               # #[wasm_bindgen] typed boundary for web/
│   └── paraph-server/                # Single static musl binary (`paraph`)
│       ├── Cargo.toml
│       ├── migrations/
│       │   ├── postgres/             # Embedded Postgres 15+ SQL migrations
│       │   └── sqlite/               # Embedded SQLite (WAL + FTS5) SQL migrations
│       └── src/
│           ├── main.rs               # CLI entry: serve | backup | restore | export-all
│           ├── config.rs             # TOML + PARAPH__ env loader & validation
│           ├── api/                  # REST handlers + single HTTP response envelope
│           ├── auth/                 # OIDC PKCE S256, sessions, __Host-paraph_* cookies
│           ├── rooms/                # RoomHub, DocRoom actor, WS framing, 250ms batcher
│           ├── store/                # Postgres & SQLite implementations
│           └── backup.rs             # Online backup & restore (tar.zst + SHA-256 manifest)
├── packages/
│   └── loro-prosemirror/             # In-repo owned fork of loro-prosemirror (strict TS)
└── web/                              # Vue 3 + Tiptap v3 + CodeMirror 6 + Tailwind SPA
    ├── package.json
    └── src/
```

---

### 5.2 Shared Crate: `crates/paraph-core` (Server `rlib` + Browser WASM)

`paraph-core` holds every piece of document and collaboration logic that must never diverge between browser and server. It depends only on pure, deterministic, WASM-compatible crates (`loro = "=1.18.0"`, `serde`, `serde_json`, `pulldown-cmark`, `similar`, `sha2`, and optional `wasm-bindgen` behind `#[cfg(target_arch = "wasm32")]`), with zero I/O, clocks, or network calls (timestamps and IDs are passed in as explicit arguments).

#### Public Rust API & Responsibilities

```rust
/// Verified identity passed by server auth middleware or browser session context.
pub struct VerifiedActor {
    pub actor_key: String,      // "user:<uuid>" or "link:<uuid>:<anon_id>"
    pub display_name: String,
    pub role: Role,             // View | Comment | Suggest | Edit | Owner
}

// 1. Canonical Schema & Style Configuration (`schema.rs`)
pub fn configure_loro_styles(doc: &LoroDoc);
pub fn init_empty_doc(doc: &LoroDoc) -> Result<(), CoreError>;
pub fn validate_doc_schema(doc: &LoroDoc) -> Result<(), SchemaError>;
pub fn export_prosemirror_json(doc: &LoroDoc, mode: ViewProjection) -> Result<Vec<u8>, CoreError>;
pub fn import_prosemirror_json(doc: &LoroDoc, pm_json: &[u8]) -> Result<(), CoreError>;

// 2. Suggest-Role Builder & Server Shadow/Fork Validator (`suggest.rs`)
pub fn build_suggest_text_edit(
    doc: &LoroDoc,
    container_id: &ContainerID,
    delete_range: Range<usize>,
    insert_text: &str,
    actor: &VerifiedActor,
    ctx: &SuggestCoalesceContext, // { active_sug_id, now_ms, coalesce_window_ms: 5000 }
) -> Result<SuggestOpResult, CoreError>;

pub fn validate_suggest_update(
    baseline_doc: &LoroDoc,
    suggest_shadow: &mut Option<LoroDoc>, // Hot pre-synced fork for O(|Delta|) happy path
    update_bytes: &[u8],
    actor: &VerifiedActor,
    max_doc_bytes: usize,
) -> Result<ValidatedSuggestDelta, SuggestViolation>;

// 3. Single, Bulk, Multi-Block & Nested 4-Way Accept/Reject (`resolution.rs`)
pub fn accept_suggestion(doc: &LoroDoc, sug_id: &str) -> Result<ResolutionOutcome, CoreError>;
pub fn reject_suggestion(doc: &LoroDoc, sug_id: &str) -> Result<ResolutionOutcome, CoreError>;
pub fn withdraw_own_suggestion(
    doc: &LoroDoc,
    sug_id: &str,
    actor_key: &str,
) -> Result<ResolutionOutcome, CoreError>;
pub fn accept_all_suggestions(doc: &LoroDoc) -> Result<Vec<ResolutionOutcome>, CoreError>;
pub fn reject_all_suggestions(doc: &LoroDoc) -> Result<Vec<ResolutionOutcome>, CoreError>;
pub fn extract_open_suggestions(doc: &LoroDoc) -> Vec<SuggestionSummary>;

// 4. Lossless GFM Projection & Two-Level Raw-Markdown Diff (`markdown.rs`)
pub fn project_markdown(
    doc: &LoroDoc,
    mode: MarkdownExportMode,   // AcceptedBaseline | CriticMarkup
    open_comments: &[ResolvedCommentSpan],
) -> Result<ProjectedMarkdown, CoreError>; // { markdown: String, line_badges: Vec<LineBadge> }

pub fn apply_raw_markdown_edit(
    doc: &LoroDoc,
    new_markdown: &str,
    mode: WriteMode,            // DirectEdit | AsSuggestion { sug_id, now_ms }
    actor: &VerifiedActor,
) -> Result<MarkdownDiffStats, CoreError>;

// 5. Stale-Approval Detection & Historical Version Diff (`approval.rs`)
pub fn compute_frontiers_attestation_hash(frontiers: &Frontiers, baseline_pm_json: &[u8]) -> [u8; 32];
pub fn check_approval_staleness(
    approved_pm_json: &[u8],
    current_doc: &LoroDoc,
) -> Result<ApprovalFreshness, CoreError>; // Fresh | Outdated { edit_count: u32 }
pub fn diff_prosemirror_versions(
    older_pm_json: &[u8],
    newer_pm_json: &[u8],
    authors: &[AuthorAttribution],
) -> Result<Vec<DiffBlock>, CoreError>;
```

#### How `validate_suggest_update` Rejects Forged Updates on the Server
When a WebSocket client whose effective role is `Suggest` sends a `MsgSync` update frame:
1. `DocRoom` maintains a hot shadow copy (`suggest_shadow: LoroDoc`, initially created via `room_doc.fork()` and kept in lockstep on valid commits) so normal `Suggest` keystrokes validate in $O(|\Delta|)$ without cloning the full document on every keystroke.
2. `validate_suggest_update` attaches a `subscribe_root` diff collector to `suggest_shadow` and imports `update_bytes` (catching malformed binary frames and enforcing `max_doc_bytes`).
3. It runs `validate_doc_schema(&suggest_shadow)` and checks four strict invariants over every `DiffEvent` (`TextDiff`, `ListDiff`, `MapDiff`) against `baseline_doc`:
   - **Invariant 1 (No unauthorized raw deletions):** Every deleted character range in `LoroText` and every removed child `LoroMap` in `LoroList` must have carried `suggestionInsert:<id>` (or `suggestionBlock.op == "insert"`) in `baseline_doc` with `authorId == actor.actor_key` (permitting a suggestor to backspace their own unaccepted insertion, while blocking raw deletion of baseline text or another user's suggestion).
   - **Invariant 2 (Every insertion is marked for this actor):** Every newly inserted character span must carry `suggestionInsert:<id>` with `authorId == actor.actor_key` and `authorName == actor.display_name`, and every newly inserted `LoroMap` block must carry a valid `suggestionBlock` (`op: "insert" | "split"`, `authorId == actor.actor_key`) or contain solely `suggestionInsert`-marked text by `actor.actor_key`.
   - **Invariant 3 (No unauthorized mark/attribute stripping or Accept/Reject):** On pre-existing characters and blocks, the delta may only add `suggestionDelete:<id>` or `suggestionFormat:<id>:<markType>` (or `suggestionBlock` with `op: "delete" | "attr" | "split" | "join"`) attributed to `actor.actor_key`, or unmark/clear a suggestion key whose `baseline_doc` `authorId == actor.actor_key` (self-withdraw). Stripping committed content marks (`bold`, `link`, etc.) directly or removing another user's `suggestion*` mark (forging an Accept or Reject) fails immediately.
   - **Invariant 4 (Nested parent linkage):** Any `suggestionDelete:<id>` or `suggestionInsert:<id>` overlapping an existing `suggestionInsert:<parent_id>` where `parent.authorId != actor.actor_key` must set `parentId == Some(parent_id)`.
4. **On pass:** `room_doc.import(update_bytes)` applies the verified bytes to the authoritative room document in $O(|\Delta|)$, queues persistence, and broadcasts to peers.
5. **On violation:** `suggest_shadow` is discarded (lazily re-forked from clean `room_doc` on the next `Suggest` check), `room_doc` remains 100% untouched, `audit_logs` records `sync.auth_violation` with violation reason and actor metadata, and `paraph-server` closes the offending WebSocket with code **`4403`**.

#### Browser WASM Boundary (`wasm.rs`)
`wasm-bindgen` exports a thin, stateful `WasmDocEngine` wrapper holding a WASM-side `LoroDoc` mirror (or operating over zero-copy `&[u8]` update bridges with `loro-crdt` in JS) plus stateless JSON/binary functions (`projectMarkdown`, `applyRawMarkdownEdit`, `acceptSuggestion`, `rejectSuggestion`, `acceptAllSuggestions`, `rejectAllSuggestions`, `checkApprovalStaleness`, `diffVersions`), typed strictly with generated `.d.ts` definitions and zero `any`.

---

### 5.3 Server Binary: `crates/paraph-server` (`paraph`)

#### Single-Binary Service Topology

```text
+-----------------------------------------------------------------------------+
|                  Single Static Musl Rust Binary (`paraph`)                  |
|                                                                             |
|  +-------------------+   +----------------------+   +--------------------+  |
|  | Embedded SPA      |   | Axum HTTP REST API   |   | Auth / OIDC /      |  |
|  | (`rust-embed`     |   | (Docs, Comments,     |   | ShareLink Guard    |  |
|  |  `web/dist`)      |   |  Links, Approvals)   |   | (`openidconnect`)  |  |
|  +---------+---------+   +----------+-----------+   +---------+----------+  |
|            |                        |                         |             |
|            +------------+-----------+-------------------------+             |
|                         v                                                   |
|  +-----------------------------------------------------------------------+  |
|  | RoomHub (DashMap / RwLock<HashMap<Uuid, DocRoomHandle>>)              |  |
|  |  ┌─────────────────────────────────────────────────────────────────┐  |  |
|  |  │ DocRoom Tokio Actor (1 bounded mpsc task per active doc;        │  |  |
|  |  │ unloads cleanly after 5m idle after flushing final snapshot)    │  |  |
|  |  │  - `room_doc: LoroDoc` (always attached, never checked out)     │  |  |
|  |  │  - `suggest_shadow: Option<LoroDoc>` (`paraph-core` validator)  │  |  |
|  |  │  - `ephemeral: EphemeralStore` (30s TTL, server-sanitized)      │  |  |
|  |  │  - `peers: HashMap<ConnId, PeerSession>` (live atomic Role)     │  |  |
|  |  │  - `wal_batcher`: 250ms / 64 KiB flush + 200-op compaction      │  |  |
|  |  └─────────────────────────────────────────────────────────────────┘  |  |
|  +-----------------------------------+-----------------------------------+  |
|                                      v                                      |
|  +-----------------------------------------------------------------------+  |
|  | `Store` Trait (`crates/paraph-server/src/store`)                      |  |
|  |   ├── `PgStore`     (`sqlx::PgPool`, PostgreSQL 15+, GIN FTS)         |  |
|  |   └── `SqliteStore` (`sqlx::SqlitePool`, WAL + FTS5, single-writer)   |  |
|  +-----------------------------------------------------------------------+  |
+-----------------------------------------------------------------------------+
```

#### Binary WebSocket Protocol (`GET /api/v1/docs/{doc_id}/ws`)

Handled via `axum::extract::ws::WebSocketUpgrade` with bounded resource limits (`max_message_size = 1 MiB`, `max_frame_size = 256 KiB`, per-peer outbound `mpsc::channel(128)` dropping slow stalled sockets cleanly with `1008 Policy Violation`, server `Ping` every `20s`, `30s` idle timeout).

Every binary WebSocket message begins with a 1-byte outer frame tag (`u8`):

| Outer Tag | Sub-Tag (`u8`) | Direction | Payload Wire Layout & Semantics |
| :--- | :--- | :--- | :--- |
| **`0x00` (`MsgSync`)** | `0x00` (`SyncStep1`) | Both | `[snapshot_epoch: u64_be][restore_epoch: u64_be][flags: u8 (bit0 = has_unpushed_local_ops)][vv_bytes: VersionVector::encode()]`. Initiates state reconciliation. |
| **`0x00` (`MsgSync`)** | `0x01` (`SyncStep2`) | Both | `[snapshot_epoch: u64_be][loro_bytes]`. Missing operations exported via `doc.export(ExportMode::updates(&peer_vv))` (or `ExportMode::Snapshot` if `peer_vv` is empty). |
| **`0x00` (`MsgSync`)** | `0x02` (`Update`) | Both | `[snapshot_epoch: u64_be][loro_bytes]`. Live incremental delta from `LoroDoc::subscribe_local_update` / `ExportMode::updates`. |
| **`0x00` (`MsgSync`)** | `0x03` (`FullReset`) | Server -> Client | `[snapshot_epoch: u64_be][restore_epoch: u64_be][snapshot_bytes]`. Sent when a clean reconnecting client's `snapshot_epoch` predates a shallow snapshot compaction. |
| **`0x01` (`MsgEphemeral`)** | `0x00` | Both | Raw Loro `EphemeralStore` bytes (`store.encode(ephemeral_key)` or `store.encode_all()` on initial join). **Server-sanitized** (see below). |
| **`0x02` (`MsgAuthStatus`)** | `0x00` | Server -> Client | UTF-8 JSON `{ ephemeralKey, actorKey, role, canEdit, canSuggest, canComment, snapshotEpoch, restoreEpoch, errorCode?, reason? }`. Sent on connect and immediately on live ACL/expiry/epoch transitions. |
| **`0x03` (`MsgDocEvent`)** | `0x00` | Server -> Client | UTF-8 JSON `{ type: "comment.upserted" \| "comment.resolved" \| "comment.reopened" \| "approval.updated" \| "version.created" \| "doc.updated", data }`. |

*(Mutations to comments, share links, document metadata, version naming/restores, and review approvals execute over standard authenticated HTTP JSON `POST`/`PATCH`/`DELETE` endpoints sharing one consistent response envelope `{ "data": ... }` / `{ "error": { "code": "...", "message": "..." } }`, and immediately emit `MsgDocEvent` through the `DocRoom` actor.)*

#### Per-Frame Authorization & Ephemeral Sanitization
Permissions are enforced on **every single WebSocket frame** inside the `DocRoom` actor loop, never solely at HTTP upgrade time:
1. **Live Revocation, Downgrade & Link Expiry:**
   - Before processing any frame, `DocRoom` checks `peer.role > Role::Revoked` and `peer.link_expires_at.map_or(true, |exp| now < exp)`.
   - When a share link is revoked or a member's role changes via REST API, `RoomHub::notify_acl_change(doc_id)` messages the `DocRoom` actor immediately:
     - Revoked or expired -> sends `MsgAuthStatus(Revoked)` and closes socket with **`4401`**.
     - Downgraded `Edit -> Suggest` or `Suggest -> View` -> updates `peer.role` in place and pushes `MsgAuthStatus(new_role)` so the client editor flips mode immediately without dropping the socket.
2. **Server-Sanitized `MsgEphemeral`:**
   - On connect, `DocRoom` assigns each socket a unique `ephemeral_key` (`conn_<u64>`).
   - Incoming `MsgEphemeral` bytes are decoded into a scratch `EphemeralStore`. Any key other than the sender's own `ephemeral_key` is discarded. The server overwrites `user: { id, name, colorIndex, avatarUrl }` and `role` from its verified session/link state while retaining bounded cursor (`anchor`, `focus`, <= `256 B` each), `mode`, and `activeThreadId`, applies the sanitized entry to the room's `EphemeralStore`, and broadcasts `room_ephemeral.encode(&ephemeral_key)`. On socket close, `room_ephemeral.delete(&ephemeral_key)` broadcasts immediate presence cleanup.
3. **CRDT Write Gate (`MsgSync / SyncStep2` & `Update`):**
   - **`View` / `Comment`:** Rejected at the 2-byte header check before touching Loro. Writes `sync.auth_violation` to `audit_logs` and replies with `MsgAuthStatus(ERR_READ_ONLY)`.
   - **`Suggest`:** Validated through `paraph_core::validate_suggest_update` (Section 5.2). Forged raw deletions, unmarked insertions, spoofed `authorId`s, or unauthorized Accept/Reject mutations are discarded, logged to `audit_logs`, and closed with **`4403`**.
   - **`Edit` / `Owner`:** Validated against `validate_doc_schema` and `max_doc_bytes`, imported into `room_doc` (and `suggest_shadow` if initialized), queued in the WAL batcher, and broadcast.

#### `DocRoom` Actor Persistence, `250ms` WAL Batcher & Rolling Compaction
1. **Cold Room Load (`< 5ms` typical):**
   Loads `(snapshot_epoch, last_seq, snapshot_blob)` from `doc_snapshots` + tail rows `SELECT seq, update_blob FROM doc_updates WHERE doc_id = $1 AND seq > $2 ORDER BY seq ASC`. Initializes `LoroDoc`, calls `paraph_core::configure_loro_styles(&doc)`, imports `snapshot_blob` and tail `update_blob`s, and asserts `!doc.is_detached()`.
2. **Hot Write Path:**
   Accepted updates fan out to in-memory room peers immediately (`< 1ms`) and append to `DocRoom`'s write-behind buffer, flushing to `doc_updates` every **`250ms`**, immediately when buffered bytes reach **`64 KiB`**, or synchronously before completing a clean room shutdown.
3. **Rolling Snapshot Compaction:**
   Triggered after **`200`** persisted `doc_updates`, every **`5 minutes`** on dirty rooms, or on **`5-minute` idle room unload**:
   - Exports `doc.export(ExportMode::Snapshot)` (or `ExportMode::shallow_snapshot` if crossing the `10 MiB` threshold while idle, per Section 4.2.3), upserts `doc_snapshots` (`last_seq`, `version_vector`, `frontiers`, `snapshot_blob`), deletes compacted `doc_updates WHERE doc_id = $1 AND seq <= $last_seq`, projects clean baseline GFM via `paraph_core::project_markdown` to update `docs.content_md` + FTS index, refreshes `suggestions` metadata rows, and re-evaluates `docs.review_status` staleness.

#### Configuration & CLI Surface
Following `~/.agents/CODING_STANDARDS.md`:
- Structured logging via `tracing` + `tracing-subscriber`: **JSON to `stdout`** for `paraph serve`, **human-readable text to `stderr`** for CLI subcommands (`backup`, `restore`, `export-all`).
- Configuration loads from TOML (`--config /etc/paraph/config.toml`, shipping with a commented `config.sample.toml`) overlaid by `__`-nested environment variables prefixed with **`PARAPH__`** (e.g., `PARAPH__SERVER__LISTEN="127.0.0.1:8080"`, `PARAPH__DB__URL="sqlite:///var/lib/paraph/paraph.db"`, `PARAPH__OIDC__ISSUER_URL`, `PARAPH__OIDC__CLIENT_ID`, `PARAPH__OIDC__CLIENT_SECRET`, `PARAPH__APP__PUBLIC_URL`).
- All CLI commands run non-interactively, exit non-zero on error, and name the concrete remediation in error messages:
  - `paraph serve [--config path]`
  - `paraph backup --out /backups/paraph-2026-11-20.tar.zst [--config path]`
  - `paraph restore --in /backups/paraph-2026-11-20.tar.zst --confirm-empty-target [--config path]`
  - `paraph export-all --out /backups/paraph-takeout.tar.zst [--config path]`
  - `paraph git-sync --repo /srv/docs-repo [--team name] [--direction both|pull|push] [--push] [--dry-run] [--config path]`
  - `paraph mcp [--url URL] [--token TOKEN]` (stdio bridge to `/mcp`)

---

### 5.4 Database Schema (`sqlx`: PostgreSQL 15+ DDL & SQLite WAL + FTS5)

#### Canonical PostgreSQL 15+ Schema (`crates/paraph-server/migrations/postgres/`)

```sql
-- 1. Users (OIDC identities + optional break-glass local admin)
CREATE TABLE users (
    id                  UUID PRIMARY KEY,               -- UUIDv7
    oidc_issuer         TEXT,
    oidc_subject        TEXT,
    email               TEXT NOT NULL UNIQUE,
    display_name        TEXT NOT NULL,
    avatar_url          TEXT,
    color_index         SMALLINT NOT NULL DEFAULT 0 CHECK (color_index BETWEEN 0 AND 7),
    is_instance_admin   BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash       TEXT,                           -- Argon2id; NULL for pure OIDC accounts
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at        TIMESTAMPTZ,
    UNIQUE (oidc_issuer, oidc_subject)
);

-- 2. Authenticated Browser Sessions (__Host-paraph_session stores raw 256-bit token; DB stores SHA-256)
CREATE TABLE sessions (
    token_hash          BYTEA PRIMARY KEY,              -- SHA-256(raw session token)
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip_addr             TEXT,
    user_agent          TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_active_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at          TIMESTAMPTZ NOT NULL,
    revoked_at          TIMESTAMPTZ
);
CREATE INDEX idx_sessions_user ON sessions (user_id) WHERE revoked_at IS NULL;

-- 3. Documents
CREATE TABLE docs (
    id                      UUID PRIMARY KEY,           -- UUIDv7
    slug                    TEXT NOT NULL UNIQUE,       -- URL-safe short ID + optional slug
    title                   TEXT NOT NULL DEFAULT 'Untitled',
    owner_id                UUID NOT NULL REFERENCES users(id),
    tags                    TEXT[] NOT NULL DEFAULT '{}',
    review_status           TEXT NOT NULL DEFAULT 'draft'
                            CHECK (review_status IN ('draft', 'in_review', 'approved', 'approved_outdated', 'changes_requested')),
    restore_epoch           BIGINT NOT NULL DEFAULT 0,  -- Incremented on version restore
    content_md              TEXT NOT NULL DEFAULT '',   -- Accepted baseline GFM projection
    search_tsv              TSVECTOR GENERATED ALWAYS AS (
                                setweight(to_tsvector('english', coalesce(title, '')), 'A') ||
                                setweight(to_tsvector('english', coalesce(content_md, '')), 'B')
                            ) STORED,
    open_suggestions_count  INT NOT NULL DEFAULT 0,
    open_comments_count     INT NOT NULL DEFAULT 0,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    trashed_at              TIMESTAMPTZ
);
CREATE INDEX idx_docs_search ON docs USING GIN (search_tsv) WHERE trashed_at IS NULL;
CREATE INDEX idx_docs_owner  ON docs (owner_id, updated_at DESC) WHERE trashed_at IS NULL;

-- 4. Explicit Document Members
CREATE TABLE doc_members (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit', 'owner')),
    added_by            UUID REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, user_id)
);

-- 5. Capability Share Links
CREATE TABLE share_links (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    label               TEXT NOT NULL DEFAULT '',
    token_hash          BYTEA NOT NULL UNIQUE,          -- SHA-256(raw sl_<32-base62>); raw secret never stored
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit')),
    require_login       BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash       TEXT,                           -- Optional Argon2id link password
    expires_at          TIMESTAMPTZ,
    max_uses            INT,
    use_count           INT NOT NULL DEFAULT 0,
    created_by          UUID NOT NULL REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at          TIMESTAMPTZ
);
CREATE INDEX idx_share_links_doc ON share_links (doc_id) WHERE revoked_at IS NULL;

-- 6. Loro CRDT Persistence: Compacted Snapshots + Incremental Update WAL
CREATE TABLE doc_snapshots (
    doc_id                      UUID PRIMARY KEY REFERENCES docs(id) ON DELETE CASCADE,
    snapshot_epoch              BIGINT NOT NULL DEFAULT 0, -- Incremented on shallow_snapshot truncation
    last_seq                    BIGINT NOT NULL DEFAULT 0,
    version_vector              BYTEA NOT NULL,            -- Loro VersionVector::encode()
    frontiers                   BYTEA NOT NULL,            -- Loro Frontiers::encode()
    shallow_since_frontiers     BYTEA,                     -- NULL if full history; set if is_shallow()
    snapshot_blob               BYTEA NOT NULL,            -- Loro ExportMode::Snapshot or shallow_snapshot
    byte_size                   INT NOT NULL,
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE doc_updates (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    seq                 BIGINT GENERATED ALWAYS AS IDENTITY,
    snapshot_epoch      BIGINT NOT NULL,
    actor_user_id       UUID REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       UUID REFERENCES share_links(id) ON DELETE SET NULL,
    actor_key           TEXT NOT NULL,
    update_blob         BYTEA NOT NULL,                 -- Loro ExportMode::updates bytes
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, seq)
);

-- 7. Suggestions Metadata Projection & Card Discussion Threads
CREATE TABLE suggestions (
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    id                  TEXT NOT NULL,                  -- Matches CRDT `sug_<uuidv7>` key
    parent_id           TEXT,                           -- Non-null when nested inside another author's suggestion
    author_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    author_link_id      UUID REFERENCES share_links(id) ON DELETE SET NULL,
    author_key          TEXT NOT NULL,
    author_name         TEXT NOT NULL,
    status              TEXT NOT NULL DEFAULT 'open'
                        CHECK (status IN ('open', 'accepted', 'rejected', 'superseded')),
    summary_text        TEXT NOT NULL DEFAULT '',
    resolved_by         UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at         TIMESTAMPTZ,
    PRIMARY KEY (doc_id, id)
);

-- 8. Anchored Comments (Loro Binary Cursors) & Threaded Replies
CREATE TABLE comments (
    id                      UUID PRIMARY KEY,
    doc_id                  UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    suggestion_id           TEXT,                       -- NULL for range comment; set for suggestion reply thread
    start_cursor            BYTEA,                      -- Cursor::encode() created with Side::Right
    end_cursor              BYTEA,                      -- Cursor::encode() created with Side::Left
    start_container_id      TEXT,                       -- LoroText ContainerID string for fast diagnostics
    end_container_id        TEXT,
    quoted_text             TEXT NOT NULL DEFAULT '',
    anchor_orphaned         BOOLEAN NOT NULL DEFAULT FALSE,
    status                  TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    created_by_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    created_by_link_id      UUID REFERENCES share_links(id) ON DELETE SET NULL,
    created_by_name         TEXT NOT NULL,
    resolved_by_user_id     UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at             TIMESTAMPTZ
);
CREATE INDEX idx_comments_doc ON comments (doc_id, status);

CREATE TABLE comment_messages (
    id                  UUID PRIMARY KEY,
    comment_id          UUID NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    author_user_id      UUID REFERENCES users(id) ON DELETE SET NULL,
    author_name         TEXT NOT NULL,
    body_md             TEXT NOT NULL,
    mentions            UUID[] NOT NULL DEFAULT '{}',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    edited_at           TIMESTAMPTZ
);
CREATE INDEX idx_comment_messages_parent ON comment_messages (comment_id, created_at ASC);

-- 9. Version History & Cryptographic Doc Sign-Off Approvals
CREATE TABLE doc_versions (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    version_num         INT NOT NULL,
    label               TEXT,
    kind                TEXT NOT NULL CHECK (kind IN ('auto', 'manual', 'approval', 'restore', 'import')),
    snapshot_epoch      BIGINT NOT NULL,
    version_vector      BYTEA NOT NULL,                 -- Loro VersionVector::encode()
    frontiers           BYTEA NOT NULL,                 -- Loro Frontiers::encode()
    frontiers_hash      BYTEA NOT NULL,                 -- SHA-256(frontiers || pm_json_zstd)
    pm_json_zstd        BYTEA NOT NULL,                 -- zstd ProseMirror JSON (survives shallow compaction)
    content_md_zstd     BYTEA NOT NULL,                 -- zstd clean accepted-baseline GFM
    authors_summary     JSONB NOT NULL DEFAULT '[]',    -- [{actorKey, name, colorIndex, additions, deletions}]
    created_by          UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (doc_id, version_num)
);

CREATE TABLE doc_approvals (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    reviewer_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    requested_by        UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status              TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'changes_requested')),
    version_id          UUID REFERENCES doc_versions(id),
    frontiers_hash      BYTEA,                          -- Exact attested digest at approval click
    note                TEXT,
    requested_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at          TIMESTAMPTZ,
    UNIQUE (doc_id, reviewer_id)
);

-- 10. Content-Addressed Image Attachments
CREATE TABLE attachments (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    sha256_hex          TEXT NOT NULL,
    mime_type           TEXT NOT NULL,
    byte_size           BIGINT NOT NULL,
    original_filename   TEXT NOT NULL,
    uploaded_by         UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_attachments_doc ON attachments (doc_id);

-- 11. Append-Only Audit Log
CREATE TABLE audit_logs (
    id                  BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    occurred_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor_user_id       UUID REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id       UUID REFERENCES share_links(id) ON DELETE SET NULL,
    actor_anon_id       TEXT,
    ip_addr             TEXT,
    user_agent          TEXT,
    doc_id              UUID,                           -- Untied FK so audit rows survive hard-purge
    action              TEXT NOT NULL,                  -- e.g. 'doc.open', 'share_link.create', 'sync.auth_violation'
    metadata            JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX idx_audit_doc_time ON audit_logs (doc_id, occurred_at DESC);
CREATE INDEX idx_audit_time     ON audit_logs (occurred_at DESC);
```

#### SQLite (WAL + FTS5) Equivalence (`crates/paraph-server/migrations/sqlite/`)
- Configured via `SqliteConnectOptions`: `journal_mode(SqliteJournalMode::Wal)`, `synchronous(SqliteSynchronous::Normal)`, `foreign_keys(true)`, `busy_timeout(Duration::from_secs(5))`, using a dedicated serialized write pool (`max_connections = 1`) for mutations and a concurrent read pool (`max_connections = 8`) so writers never contend on `SQLITE_BUSY`.
- Type mappings in `migrations/sqlite/`: `UUID` -> `TEXT` (hyphenated lowercase UUIDv7 for lexicographic B-tree locality), `TIMESTAMPTZ` -> `TEXT` (RFC 3339 UTC ISO-8601), `BYTEA` -> `BLOB`, `JSONB` / `TEXT[]` / `UUID[]` -> `TEXT` (JSON), and `doc_updates.seq` -> `INTEGER` allocated monotonically per `doc_id` inside the write transaction (`COALESCE(MAX(seq), 0) + 1`) or `INTEGER PRIMARY KEY AUTOINCREMENT`.
- Full-text search uses an external-content **SQLite `FTS5`** virtual table kept in sync via `AFTER INSERT` / `AFTER UPDATE` / `AFTER DELETE` triggers on `docs`:
  ```sql
  CREATE VIRTUAL TABLE docs_fts USING fts5(
      doc_id UNINDEXED,
      title,
      content_md,
      tokenize = 'porter unicode61'
  );
  ```
- Every `Store` method is integration-tested in CI across both ephemeral PostgreSQL 16 and file-backed SQLite WAL.

---

### 5.5 Editor & Frontend (`web/`)

Aligned strictly with `~/.agents/CODING_STANDARDS.md`:
- **Build & Type Safety:** **Bun** (`bun install --frozen-lockfile`, `bun run build`, `bun test`), **TypeScript `strict: true`**, `noUncheckedIndexedAccess: true`, **zero `any`**, and zero `as unknown as T` type-quieting casts.
- **UI Framework & Design System:** **Vue 3** (`<script setup lang="ts">`), **Pinia** strictly for cross-component shared state (`authStore`, `docSessionStore`, `uiThemeStore`), **Tailwind CSS** wired to the design tokens established in `docs/design.md`, and **`shadcn-vue` / `reka-ui`** accessible primitives for dialogs, popovers, dropdowns, sheets, and tooltips.
- **Single API Client & Clean Copy:** All HTTP and WebSocket transport lives in `web/src/api/client.ts`; Vue components never call `fetch` or construct raw `WebSocket` instances. UI copy obeys the zero-fluff standard: no taglines or explanatory helper sentences explaining obvious controls.
- **Editor Composition:**
  1. **Tiptap v3 Headless Core (`@tiptap/core`, `@tiptap/vue-3`, `@tiptap/pm` + MIT GFM node/mark extensions):** Renders the editorial prose column (`680px` to `720px` reading measure).
  2. **Owned `packages/loro-prosemirror`:** Synchronizes ProseMirror state with `loro-crdt@1.18.0` WASM (`LoroSyncPlugin`, `LoroUndoPlugin`, `LoroCursorPlugin`), extended to map colon-prefixed `suggestionInsert:<id>`, `suggestionDelete:<id>`, and `suggestionFormat:<id>:<markType>` marks, `suggestionBlock` node attributes, and `ContainerID <-> pos` lookup tables for `Cursor` comments.
  3. **`paraph-core` WASM:** Invoked synchronously in the browser for `Suggest`-mode transaction building, single/bulk/nested Accept & Reject, `Viewing` clean-baseline projection, stale-approval badge checks, and raw-Markdown structural diffing.
  4. **CodeMirror 6 (`@codemirror/view`, `@codemirror/state`, `@codemirror/lang-markdown`):** Mounted lazily on `Rich <-> Markdown` toggle (`⌘⇧M`) with custom gutter markers for open comments and suggestions.
  5. **1D Gutter Physics Composable (`useGutterLayout.ts`):** Reads anchor `top` coordinates in one batched `requestAnimationFrame` pass on `ResizeObserver` / ProseMirror transaction settle, runs a pure arithmetic non-overlapping interval solver (`minGap = 8px` centered on the focused card), and applies GPU-composited `transform: translateY(...)` offsets with zero layout thrashing.

---

### 5.6 Dependency Governance & Additional Dependencies Requiring Approval

The build brief pre-authorized: `axum`, `tokio`, WebSockets (`axum::extract::ws`), `sqlx` (Postgres + SQLite), `rust-embed`, `openidconnect`, `loro` (`1.18.0`), `loro-crdt` (`1.18.0` WASM), Tiptap v3 / ProseMirror, `loro-prosemirror` (forked), and fallback `yrs` / `yjs` / `y-prosemirror`.

Supporting crates and frontend packages beyond that list were approved individually before use:

| Layer | Crate / Package | Purpose | Why Standard Library / Pre-Named Deps Do Not Cover It |
| :--- | :--- | :--- | :--- |
| **`paraph-core` & WASM** | `wasm-bindgen`, `js-sys`, `serde-wasm-bindgen` | Rust <-> Browser TypeScript WASM ABI | Required to expose `paraph-core` functions to TypeScript in `wasm32-unknown-unknown`. |
| **`paraph-core`** | `pulldown-cmark` | CommonMark + GFM AST parser (tables, tasklists, strikethrough) | Pure-Rust, zero-unsafe-FFI GFM parser compiling cleanly to both musl and `wasm32`. |
| **`paraph-core`** | `similar` | Myers sequence & slice diffing | Powers Level 1 block diff and Level 2 inline character diff in `paraph-core` without pulling JS diff libs. |
| **`paraph-core` & `server`** | `serde`, `serde_json` | Typed JSON serialization | Needed for REST envelopes, ProseMirror JSON snapshots, `MsgAuthStatus`, and `MsgDocEvent`. |
| **`paraph-core` & `server`** | `uuid` (`v7`, `serde`), `sha2`, `rand` | UUIDv7 IDs, SHA-256 token/attachment/attestation hashing, CSPRNG tokens | Rust `std` has no CSPRNG, SHA-256, or UUIDv7 implementation. |
| **`paraph-server`** | `clap` (derive), `toml` | CLI subcommands (`serve`, `backup`, `restore`, `export-all`) & `config.toml` parsing | Non-interactive typed CLI flags (`--config`) and TOML config parsing per coding standards. |
| **`paraph-server`** | `tracing`, `tracing-subscriber` | Structured JSON (`stdout`) and CLI text (`stderr`) logging | Standard async ecosystem observability paired with `tokio` and `axum`. |
| **`paraph-server`** | `argon2` | Password hashing for optional link passwords and break-glass local admin | Memory-hard password hashing (`Argon2id`). |
| **`paraph-server`** | `zstd`, `tar` | `pm_json_zstd` / `content_md_zstd` compression and `.tar.zst` `backup`/`restore`/`export-all` archives | Streaming archive creation and frame compression inside the single static musl binary (note: `zstd` C core compiles statically with `cc` under `zig`/`musl-gcc` in Nix, or pure-Rust `ruzstd` + `zstd` static musl toolchain). |
| **`paraph-server`** | `tower-http`, `time` | Security headers (CSP, `Referrer-Policy`), body size limits, and RFC 3339 timestamps | Standard `axum`/`tower` middleware and `sqlx`-compatible date/time handling. |
| **`web/` (Frontend)** | `vue`, `pinia`, `vue-router`, `vite`, `@vitejs/plugin-vue`, `vite-plugin-wasm` | SPA shell, shared stores, client routing, and WASM bundle loading | Matches `~/.agents/CODING_STANDARDS.md` Vue 3 + Pinia default. |
| **`web/` (UI System)** | `tailwindcss`, `reka-ui` (`shadcn-vue` primitives), `lucide-vue-next` | Styling tokens, accessible dialogs/popovers/sheets, and crisp SVG icons | Matches `~/.agents/CODING_STANDARDS.md` Tailwind + `shadcn-vue`/`reka-ui` default. |
| **`web/` (Source Editor)** | `@codemirror/state`, `@codemirror/view`, `@codemirror/lang-markdown`, `@codemirror/commands` | Raw Markdown source mode (`⌘⇧M`) with line-gutter badges | Required for Section 2.1 / 3.2 Raw Markdown coexistence mode. |

---

### 5.7 Fallback Contingency (`yrs` + `yjs` / `y-prosemirror`, Gated by Milestone 1)

`loro-prosemirror` is the highest-leverage integration risk in the stack. We bound this risk strictly inside **Milestone 1**:
1. All CRDT calls in `paraph-server` and `paraph-core` sit behind clean internal module boundaries (`schema`, `suggest`, `resolution`, `markdown`).
2. During Milestone 1, we test two live browsers co-editing headings, nested task lists, code blocks, and GFM tables over `loro-crdt@1.18.0` + `packages/loro-prosemirror` + `paraph-server`, alongside `paraph-core`'s Suggest builder and server shadow validator.
3. **Go/No-Go Gate:** If Milestone 1 uncovers a fundamental architectural blocker in `loro` `1.18.0` or `loro-prosemirror` that cannot be cleanly fixed in our in-repo fork within 2 days, we trigger the pre-approved fallback: **`yrs`** on `paraph-server` + `paraph-core` paired with **`yjs`** and **`y-prosemirror`** in `web/`, keeping 100% of the Rust `axum`/`sqlx` server, SQL schema (swapping Loro blobs/cursors for `yrs` V1 blobs/`StickyIndex`), and product UX unchanged.

---

## 6. Security & Enterprise Essentials

1. **OIDC Sign-In (`openidconnect`):**
   - Standard Authorization Code Flow with mandatory **PKCE (`S256`)**, cryptographic `state`, and ID-token `nonce` verification via the Rust `openidconnect` crate (with bounded HTTP discovery/token timeouts of `10s`).
   - Configured in `config.toml` or via `PARAPH__OIDC__ISSUER_URL`, `PARAPH__OIDC__CLIENT_ID`, `PARAPH__OIDC__CLIENT_SECRET`, and `PARAPH__APP__PUBLIC_URL` (plus optional `PARAPH__OIDC__ALLOWED_GROUPS` claim filter so operators can restrict access to an Authentik or Keycloak `paraph-users` group).
   - Authenticated sessions issue a `256-bit` CSPRNG token stored only as `SHA-256(token)` in `sessions` and delivered via **`__Host-paraph_session`** (`HttpOnly; Secure; SameSite=Lax; Path=/`), `14-day` sliding TTL, with immediate server-side revocation on sign-out.
   - Optional break-glass local admin (`PARAPH__AUTH__LOCAL_ADMIN_EMAIL` / Argon2id password) is disabled completely when `PARAPH__AUTH__DISABLE_LOCAL=true`.

2. **Share-Link Token Security & Anti-Leakage:**
   - Raw capability URL format: `https://docs.example.com/s/sl_<32-char-base62>` (`~190 bits` CSPRNG entropy).
   - Only `SHA-256(raw_token)` is stored in `share_links.token_hash`.
   - **Preventing Referer, Screenshot, and Browser-History Leaks:** Visiting `/s/sl_...` validates `token_hash`, `expires_at`, `revoked_at`, `max_uses`, and optional link password or `require_login` OIDC gate, then sets a **document-scoped `HttpOnly` capability cookie** (**`__Host-paraph_cap_{docId}`**, `HttpOnly; Secure; SameSite=Lax; Path=/`) and responds with **`303 See Other` -> `/d/{slug}`**. Stripping `/s/sl_...` from the address bar ensures screen-shares, screenshots, and external clicks never leak the secret token, reinforced by global `Referrer-Policy: no-referrer`.
   - **Effective Role Precedence:** When a signed-in user opens a valid `Suggest` capability link on a document where their explicit `doc_members` role is `View`, effective access resolves to `MAX(member_role, valid_link_role)`.

3. **Content, Attachment & XSS Hardening:**
   - Strict `Content-Security-Policy`: `default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' wss:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'`. *(Note: `'wasm-unsafe-eval'` permits standard WebAssembly instantiation for `loro-crdt` and `paraph-core` without enabling JS `'unsafe-eval'`!)*
   - Raw inline HTML tags in pasted or imported Markdown are escaped/treated as literal text by `paraph-core`, never injected as raw DOM.
   - Uploaded image attachments are validated for magic bytes and max size (`PARAPH__STORAGE__MAX_ATTACHMENT_BYTES`, default `20 MiB`), stored content-addressed by SHA-256 outside any static webroot, and served from `/api/v1/attachments/{id}` with `X-Content-Type-Options: nosniff` and `Content-Security-Policy: sandbox` (neutralizing embedded SVG scripts).

4. **Audit Log, Export (`export-all`), Retention & Backups:**
   - **Append-Only Audit Log:** Records OIDC/local sign-ins, failed auth attempts, document creation/trash/restore/purge, ACL changes, share-link creation/redemption/revocation, exports, review requests/approvals, and WebSocket `sync.auth_violation` rejections (`4401`/`4403`). Viewable per-document by `Owner` and instance-wide by `Admin`, exportable as JSONL or CSV.
   - **Zero Lock-In Export:** Per-document `.md` (clean baseline or CriticMarkup) and `.zip` review bundles in UI/API, plus `paraph export-all --out takeout.tar.zst` exporting every document as clean `.md` + version/comment/approval JSON + attachments.
   - **Retention Janitor:** Trashed documents soft-delete for `PARAPH__RETENTION__TRASH_DAYS` (default `30`) before hard purge; audit logs prune after `PARAPH__RETENTION__AUDIT_DAYS` (default `365`, `0` = retain forever).
   - **Online Backup & Restore (`paraph backup` / `paraph restore`):**
     - `paraph backup --out /backups/paraph-2026-11-20.tar.zst` creates a consistent snapshot archive containing database state + content-addressed attachments + `manifest.json` with per-file SHA-256 digests:
       - **SQLite:** Executes online non-blocking `VACUUM INTO '<temp>/db.sqlite'` via `sqlx`.
       - **PostgreSQL:** Streams a consistent `REPEATABLE READ` logical table dump (or invokes `pg_dump --format=custom` when configured) alongside attachments.
     - `paraph restore --in /backups/paraph-2026-11-20.tar.zst --confirm-empty-target` verifies every SHA-256 digest in `manifest.json` before restoring into an explicitly empty target database and attachment directory (never overwriting populated user data without explicit confirmation).

5. **Deliberately Missing from v1:**
   - SAML 2.0 (use Authentik, Keycloak, or Dex as an OIDC bridge if SAML is required)
   - SCIM 2.0 automated user/group provisioning
   - End-to-End Encryption (E2EE) / zero-knowledge server storage
   - KMS / Vault envelope encryption
   - Regex DLP scanning and invisible watermarking
   - Section-level or private-thread ACLs inside a single document
   - Multi-region or active-active multi-node room clustering

---

## 7. Risks and Hard Problems (Ranked for Rust + Loro + `loro-prosemirror`)

| Rank | Hard Problem | Why It Fails in Practice | Concrete Mitigation |
| :---: | :--- | :--- | :--- |
| **1** | **Immature upstream `loro-prosemirror` edge cases** (table row splits, nested task lists, colon-prefixed mark reconciliation, IME input) | `loro-prosemirror` is young (`145` stars, last push `2026-08-22`). Complex ProseMirror steps (`ReplaceAroundStep` when lifting/wrapping lists or splitting blocks) or multi-mark spans can desync DOM state from `LoroMap`/`LoroList`. | 1. Vendor `loro-prosemirror` directly into `packages/loro-prosemirror` on Day 1 under strict TypeScript.<br>2. Spike all GFM block types + concurrent multi-peer fuzzing in **Milestone 1** before building downstream features.<br>3. Maintain the Milestone 1 fallback gate to `yrs` + `yjs`/`y-prosemirror` (Section 5.7). |
| **2** | **Suggesting mode across ProseMirror block boundaries & nested edits** | Inline character redlines are straightforward, whereas `Enter` inside a list item, `Backspace` joining two blocks, multi-block pastes, and 4-way nested Accept/Reject easily violate ProseMirror schema rules or fragment one edit into 6 gutter cards. | 1. Constrain v1 table suggestions: cell text tracks inline; whole row/column add/delete uses `suggestionBlock` on `tableRow`/`tableCell`.<br>2. Intercept `Enter`, `Backspace` at block start, `Delete` at block end, and `Paste` via explicit ProseMirror command handlers backed by `paraph-core` rather than reverse-engineering arbitrary `ReplaceAroundStep`s post-hoc.<br>3. Verify 40+ multi-block and 4-way nested sequences via property tests in `cargo test -p paraph-core` before wiring UI cards. |
| **3** | **False positives or bypasses in server-side `Suggest`-role CRDT validation** | If browser `loro-prosemirror` emits an unexpected intermediate container diff during a legal multi-block suggestion, an overly rigid server validator kicks honest reviewers (`4403`); an overly lax one lets a tampered client delete baseline prose. | 1. Both client builder and server `validate_suggest_update` live in the **exact same crate (`paraph-core`)** tested against the exact same `loro = "=1.18.0"` engine.<br>2. Run randomized adversarial + honest property tests in CI feeding every legal Suggest command and mutated/forged Loro deltas through `validate_suggest_update`. |
| **4** | **Raw Markdown <-> Rich mode edits clobbering CRDT `OpId`s and `Cursor` anchors** | Calling `setContent(parsedMd)` recreates every `LoroMap` and `LoroText`, instantly orphaning every comment `Cursor` and destroying pending suggestions. | Forbid full-root replacement. Run `paraph-core`'s two-level diff (Level 1 block hash Myers diff + Level 2 inline `similar` diff on existing `LoroText` containers), and lock Raw Markdown to read-only for `Suggest`/`Comment`/`View` roles. |
| **5** | **Loro `OpLog` growth vs `ExportMode::shallow_snapshot` stale-peer cutoffs & detached-mode traps** | Unbounded `OpLog` bloats memory on heavily rewritten docs; conversely, calling `checkout()` on a live room (or `doc.clone()`) freezes live editing, and `shallow_snapshot` breaks incremental sync for long-offline tabs. | 1. Never call `checkout()` on a live `DocRoom` `LoroDoc`; always use `fork_at` or `doc_versions.pm_json_zstd`.<br>2. Store `pm_json_zstd` + `content_md_zstd` on every `doc_versions` row.<br>3. Track `snapshot_epoch` + refresh open comment `Cursor`s via `PosQueryResult.update` before shallow compaction, and rescue dirty offline tabs via `paraph-core` diff replay. |
| **6** | **Right-gutter card layout thrashing & cursor flag occlusion** | 30 comments/suggestions on nearby lines overlap vertically (as seen in early mockups) or trigger 60fps `getBoundingClientRect()` reflow loops; inline cursor flags cover words on the line above. | Batch anchor coordinate reads inside a single `requestAnimationFrame` pass on `ResizeObserver`/transaction settle, solve vertical positions via a pure 1D non-overlapping interval solver (`transform: translateY(...)`), and render cursor flags with non-occluding line-rail geometry. |
| **7** | **PostgreSQL vs SQLite behavioral drift under `sqlx`** | Subtle locking (`SQLITE_BUSY`), UUID/timestamp encoding, or FTS ranking differences between Postgres `TSVECTOR` and SQLite `FTS5`. | Isolate all persistence behind `Store` with dedicated `migrations/postgres` and `migrations/sqlite`, configure SQLite with a single-writer + multi-reader WAL pool, and run every store integration test against both databases in CI. |

---

## 8. Implementation Plan (Small, Independently Verifiable Milestones)

Every milestone concludes with its verifiable check executed end-to-end, an independent peer review (`Hydrogen`), cleanup of scratch directories, and user sign-off before commits.

### Milestone 1: Core Spike: Loro + `loro-prosemirror` Live Co-Editing & `paraph-core` Suggest Guard
- **Scope:**
  - Declarative `flake.nix` dev shell + Cargo workspace (`paraph-core`, `paraph-server`) + `packages/loro-prosemirror` + `web/` scaffold (`rust-embed` into single static `paraph` binary).
  - `paraph-core` compiled to both native Rust and WASM (`wasm-bindgen`): canonical GFM-isomorphic `LoroMap`/`LoroList`/`LoroText` schema, `StyleConfigMap` (`ExpandType::None` on colon-prefixed suggestion keys), `Suggest` builder, and server `validate_suggest_update` shadow/fork validator.
  - `paraph-server` in-memory `DocRoom` actor relaying `MsgSync` (`ExportMode::updates`) and server-sanitized `MsgEphemeral` (`EphemeralStore` live cursors & non-occluding name flags).
- **Verifiable check:**
  1. Launch `paraph serve` and open `http://127.0.0.1:8080/d/spike` in two headless/real browser contexts side by side. Simultaneously edit headings, nested task lists, code blocks, and GFM tables; verify live cursors, disconnect one browser (`Offline`), type in both, reconnect, and assert byte-identical converged DOM and per-peer `Mod-Z` undo.
  2. Switch Browser B to `Suggest` role, build suggestions via `paraph-core` WASM, and confirm `paraph-server` accepts valid `Suggest` updates; then inject forged WebSocket `MsgSync/Update` frames (raw baseline deletion, unmarked insertion, spoofed `authorId`, and unauthorized `unmark` of Browser A's suggestion) and verify `paraph-server` rejects every forged frame with `4403` while leaving `room_doc` untouched.

### Milestone 2: Persistence (`sqlx` Postgres + SQLite), WAL Batching, Compaction & Dashboard
- **Scope:** Implement `PgStore` and `SqliteStore` (WAL + FTS5); `doc_updates` `250ms` write-behind batcher; `doc_snapshots` rolling compaction (`200` ops / `5m` idle); `paraph-core` server-side GFM baseline projection into `docs.content_md` + full-text search; flat Docs Home UI (search, tags, status badges, create, rename, soft-trash) matching `docs/design.md`.
- **Verifiable check:** Execute 500 concurrent edits across two browsers, `kill -9` the `paraph` process, restart it, reload both browsers, and verify zero lost characters, `<10ms` cold room load from compacted snapshot, and full-text search matching body prose on both SQLite and PostgreSQL.

### Milestone 3: OIDC Sign-In, Roles, Share Links (`__Host-paraph_*`) & Live Sync Authorization
- **Scope:** `openidconnect` Authorization Code + PKCE `S256` flow + optional local bootstrap admin; `__Host-paraph_session` and `__Host-paraph_cap_{docId}` (`303` redirect from `/s/sl_...` to `/d/{slug}`); Sharing Dialog (`doc_members` + SHA-256 hashed `share_links` with role, expiry, `require_login`); live `MsgAuthStatus` push on ACL revocation/downgrade; append-only `audit_logs`.
- **Verifiable check:** Sign in against a local test OIDC provider, create a 1-hour `View` capability link, redeem it in an incognito context (verifying `/s/sl_...` strips the secret token via `303` to `/d/{slug}`), attempt a forged `MsgSync/Update` write over WebSocket and confirm `audit_logs` records `sync.auth_violation`, then revoke the link and observe immediate `4401` socket termination.

### Milestone 4: Loro `Cursor`-Anchored Gutter Comments & `@mentions`
- **Scope:** `LoroText::get_cursor` (`Side::Right` start / `Side::Left` end) + `Cursor::encode`/`decode` across single-block and multi-block `ContainerID`s; `comments` + `comment_messages` REST API + `MsgDocEvent` live push; ProseMirror `DecorationSet` highlight plugin; 1D collision-free right-gutter spring layout solver; open/reply/resolve/reopen drawer + orphan detection; `@mention` autocomplete; mobile `<768px` bottom-sheet inspector.
- **Verifiable check:** User A (`Comment` role) anchors a comment across three words in Paragraph 2 mentioning `@userB`. User B inserts two paragraphs above Paragraph 2 and types immediately before and after the commented phrase: verify the amber highlight neither drifts nor expands onto newly typed boundary characters, gutter cards never overlap, deleting Paragraph 2 transitions the thread cleanly to *"Original text deleted"*, and `Mod-Z` restores its inline anchor.

### Milestone 5: Suggesting Mode: Inline Redlines, Gutter Cards & Bulk Accept/Reject
- **Scope:** Mode switcher (`Editing` | `Suggesting` | `Viewing`); colon-prefixed `suggestionInsert:<id>`, `suggestionDelete:<id>`, and `suggestionFormat:<id>:<markType>` rendering and `5s` contiguous typing coalescing; aligned gutter suggestion cards with `Accept`, `Reject`, `Withdraw`, `Accept all`, `Reject all`, and inline card replies; `Viewing` clean accepted-baseline rendering + *"Show suggestions (N)"* toggle.
- **Verifiable check:** User B (`Suggesting`) proposes insertions, deletions, atomic replacements, and bold formatting across five sentences. User C (`Viewing`) sees clean baseline text with zero redline noise. User A (`Editing`) clicks `Accept` on two cards, `Reject` on one, `Accept all` on the remainder, and presses `Mod-Z` once to reverse `Accept all` atomically.

### Milestone 6: Multi-Block Suggestions, Nested Suggestions (4-Way Matrix) & Adversarial Fuzzing
- **Scope:** `suggestionBlock` node attributes and shared `suggestionId` grouping for paragraph splits/joins, multi-block pastes, list conversions, and table rows; nested suggestion indentation UI and all 4 parent/child resolution orderings in `paraph-core`; CI property-test suite fuzzing multi-block + nested edits through `validate_suggest_update`.
- **Verifiable check:** Alice (`Suggest`) proposes inserting a 2-paragraph section; Bob (`Suggest`) proposes replacing a phrase inside Alice's unaccepted second paragraph. Execute all 4 resolution orders (`Accept child -> Accept parent`, `Reject child -> Accept parent`, `Accept parent -> Accept/Reject promoted child`, `Reject parent -> cascade dismiss child`) and verify valid schema, clean GFM output, and single-step undo on every path.

### Milestone 7: Coexisting Raw Markdown Mode (CodeMirror 6 + `paraph-core` Diff) & Import/Export
- **Scope:** CodeMirror 6 surface toggle (`⌘⇧M`) with comment/suggestion line badges; `paraph-core` two-level AST/inline diff patching live `LoroDoc` without replacing untouched blocks or words; image attachment upload (`/api/v1/attachments/{id}` with sandbox CSP); `.md` revision upload, clean `.md` export, CriticMarkup `.md` export, `.zip` review bundle, and `paraph export-all`.
- **Verifiable check:** Attach open comments and pending suggestions to Paragraphs 1 and 3 of a 3-paragraph doc, toggle to Raw Markdown mode, rewrite Paragraph 2 and fix one typo in Paragraph 1, toggle back to Rich mode, and verify every comment `Cursor` and suggestion in Paragraphs 1 and 3 remains anchored to its exact surviving words. Verify exported `.md` parses cleanly as valid GFM.

### Milestone 8: Version History, Author Diffs, Sign-Off Approvals, Shallow Compaction & Backup CLI
- **Scope:** Auto-session and named `doc_versions` (`frontiers`, `frontiers_hash`, `pm_json_zstd`, `content_md_zstd`, `authors_summary`); Version History timeline UI with author-colored diffs (running via isolated `fork_at` or `pm_json_zstd`, never detaching live `DocRoom`) and non-destructive forward `Restore`; `Request review` / `Approve` workflow with `paraph-core` stale-approval badge (`Approved (outdated · +N edits)`) and `[Diff since approval]`; `ExportMode::shallow_snapshot` compaction + `snapshot_epoch` stale-peer handling; `paraph backup` and `paraph restore` CLI commands + retention janitor.
- **Verifiable check:** Request review from Alex; Alex clicks `Approve` (`✓ Approved`); Maya edits one sentence (`Approved (outdated · +1 edit)` with working diff view); trigger shallow snapshot compaction and verify historical `v1..vN` diffs and forward restore still succeed and a reconnecting tab reconciles across `snapshot_epoch`; run `paraph backup` and `paraph restore` into a fresh empty Postgres and SQLite target and verify bit-identical documents, comments, versions, attachments, and audit logs.
