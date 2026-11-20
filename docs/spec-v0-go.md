# Product & Technical Specification: **Margin**
**Self-Hostable Real-Time Collaborative Markdown Editor**

---

## Executive Summary & Core Stack Decisions

**Margin** is a self-hosted, single-binary collaborative document editor that gives small teams the editing, redlining ("Suggesting"), commenting, sharing, and version-history experience of Google Docs while keeping **CommonMark + GitHub Flavored Markdown (GFM)** as a first-class citizen.

| Decision Area | Recommendation | Short Rationale |
| :--- | :--- | :--- |
| **Deployment Topology** | Single Go binary (`CGO_ENABLED=0`) embedding the SPA (`go:embed`) | Trivial `systemd` or single-container homelab deploy; zero Node/Redis/K8s dependencies. |
| **Database** | **PostgreSQL 15+** (`pgx/v5`) for production; **SQLite** (`modernc.org/sqlite` in WAL mode) for local/homelab | Matches operator preference while maintaining `CGO_ENABLED=0` cross-compilation. |
| **Editor Framework** | **Tiptap v2/v3 Headless Core** (MIT packages only) + **ProseMirror** + **CodeMirror 6** (raw Markdown mode) | Gives direct access to ProseMirror transactions/plugins for Suggesting mode without paying for proprietary Tiptap Pro extensions. |
| **CRDT Engine (Client)** | **Yjs (`yjs@13.6.x`)** + `y-prosemirror` + `y-protocols` + `y-indexeddb` | Battle-tested rich-text CRDT with `Y.RelativePosition` anchors, `Y.Snapshot` history, and per-user `Y.UndoManager`. |
| **CRDT Engine (Go Server)** | **`github.com/reearth/ygo`** (pure-Go Yjs port), with `yrs` via `wazero` WASM as contingency | Runs Yjs V1/V2 codecs, `XmlFragment`, snapshots, and `suggest`-role validation natively in Go without CGo or a Node sidecar. |
| **Canonical Format** | **Yjs `Y.XmlFragment`** constrained to a strict **GFM-isomorphic ProseMirror schema** | Preserves CRDT character IDs for suggestions and comments while guaranteeing lossless structural projection to/from GFM Markdown. |
| **Auth** | **OIDC (`coreos/go-oidc/v3`)** + capability **Share Links** (SHA-256 hashed tokens) | Integrates cleanly with Authentik, Pocket ID, Keycloak, Authelia, Google, and Okta. |

---

## 1. Users, Core Jobs, and v1 Non-Goals

### Target Users
1. **Small engineering, product, and ops teams (2–30 people)** writing RFCs, design docs, runbooks, incident postmortems, and blog drafts who want Google Docs' review speed without giving up clean Markdown or self-custody.
2. **External collaborators / guests** receiving a capability link (`View`, `Comment`, `Suggest`, or `Edit`) to review a draft in 5 seconds without creating an account unless required by the link creator.
3. **Homelab & solo operators** who want `docker compose up` (or a single static binary + SQLite) behind Caddy/Traefik and their existing OIDC provider, using <256 MB idle RAM.

### Core Jobs-to-be-Done
- **Co-author live:** Multiple people write in the same doc simultaneously with sub-50ms local echo, live cursors, and collaborator presence.
- **Propose changes safely:** Reviewers switch to *Suggesting* mode (or join via a `Suggest` link) so edits appear as colored insertions and strikethrough deletions that an editor can Accept or Reject individually or in bulk.
- **Discuss in context:** Anchor threaded comments with `@mentions` to exact text phrases that stay attached even while paragraphs around them are edited.
- **Share in two clicks:** Copy a role-scoped link with optional expiry—no folder ACL maze required.
- **Sign off & audit:** Request formal doc-level sign-off from specific peers and inspect version diffs over time.
- **Move Markdown freely:** Paste, edit in raw Markdown when desired, and export clean `.md` files that drop straight into Git.

### Explicit Non-Goals for v1
1. **Not a wiki or knowledge-base tree:** Flat personal/shared document list with tags and full-text search only. No nested folder hierarchies, permission inheritance trees, backlinks graph, or Notion-style databases.
2. **Not a layout/page-design tool:** Continuous web-canvas flow (like Notion or GitHub/Dropbox Paper), not paginated letter/A4 print layout, custom fonts, text colors, or multi-column blocks. Anything that cannot serialize cleanly to GFM is out of schema.
3. **No Git two-way sync:** v1 supports `.md` import/export and HTTP API access, not automatic Git branch/PR webhooks.
4. **No multi-node horizontal scaling:** Single stateful Go server process handles active WebSocket rooms in memory. No Redis pub/sub or distributed room routing in v1.
5. **No DOCX / PDF layout import/export:** Browser print stylesheet handles basic PDF printing; native `.docx` redline conversion is out of scope.
6. **No E2EE (End-to-End Encryption):** The Go server inspects CRDT updates for compaction, search indexing, Markdown projection, and `Suggest`-role enforcement.
7. **No offline multi-doc dashboard:** Offline resilience covers an *already-open* tab surviving Wi-Fi drops/sleep via IndexedDB, not a full offline-first desktop/mobile library sync client.

---

## 2. User Experience (UX)

### 2.1 Editing Modes & Role Gating

Every open document has two orthogonal view controls in the top-right header:
1. **Interaction Mode Switcher:** `Editing` | `Suggesting` | `Viewing`
2. **Editor Surface Toggle:** `Rich` (WYSIWYG, default) | `Markdown` (CodeMirror 6 source view)

**How roles constrain modes:**
- **`Owner` / `Edit`:** Defaults to `Editing`. Can freely switch between `Editing`, `Suggesting`, and `Viewing`. Can toggle `Rich` <-> `Markdown`.
- **`Suggest`:** Defaults to `Suggesting`. Can switch between `Suggesting` and `Viewing`. `Editing` is shown disabled with tooltip *"You have Suggest access"*. `Markdown` toggle opens in **read-only** source preview.
- **`Comment`:** Locked to `Viewing` mode, with text-selection commenting enabled.
- **`View`:** Locked to `Viewing` mode; read-only, comments visible (or toggleable), no selection bubble.

**What `Viewing` mode renders:**
`Viewing` hides unaccepted `suggestion_insert` spans and renders `suggestion_delete` spans normally (without strikethrough) so readers read the **clean accepted baseline**, not noisy redlines. Reviewers in `Viewing` mode can toggle *"Show suggestions (N)"* in the view menu if they want to inspect redlines without accidentally typing.

---

### 2.2 Suggestions UX in Detail

#### Visual Styling & Author Colors
- Each user (or anonymous link session) is deterministically assigned one of **8 WCAG AA-compliant author palettes** (e.g., Emerald, Cobalt, Amber, Berry, Violet, Teal, Coral, Slate), each providing a dark foreground accent, a 12% opacity background tint, and a solid cursor color.
- **Suggested Insertion:** Text appears inline with a `12%` author-color background tint and a solid `2px` bottom underline in the author's color.
- **Suggested Deletion:** Text remains inline in `Editing`/`Suggesting` modes with a `2px` solid strikethrough in the author's color and muted `65%` text opacity.
- **Suggested Replacement (select + type over):** Rendered as `[deleted old text]` immediately followed by `[inserted new text]`, bound under a single suggestion ID so one click accepts or rejects the replacement atomically.
- **Suggested Formatting (e.g., bolding a word, changing Heading 3 -> Heading 2):** Text gets a dotted `2px` underline in the author's color; the margin card reads `Format: Add Bold` or `Format: Heading 2`.

#### Margin Cards, Accept/Reject, and Bulk Actions
- Every distinct suggestion produces a **card in the right-hand gutter**, aligned vertically with its anchor line using a collision-avoiding spring layout (if 4 suggestions occur on one line, clicking an inline span pulls its card directly adjacent to that line and shifts neighboring cards above/below).
- Card header: Author avatar + name, relative time, `[✓]` (Accept) and `[✕]` (Reject) buttons (enabled for `Owner`/`Edit`; a `Suggest` user sees `[✕ Withdraw]` only on *their own* suggestions).
- Card body: Compact action summary (`Add: "before Q3"`, `Delete: "tentatively"`, `Replace: "Postgres 14" -> "Postgres 16"`) plus an optional **reply input** so reviewers can explain *why* they suggested an edit without opening a separate comment thread.
- **Accept All / Reject All:** When `open_suggestions > 0`, a subtle review bar sits beneath the main toolbar for `Edit`/`Owner` users:
  `4 suggestions pending  ·  [↑] [↓]  ·  [✓ Accept all]  [✕ Reject all]`
  Clicking `Accept all` or `Reject all` executes inside **one single Yjs transaction**, meaning a single `Mod-Z` cleanly reverses an accidental bulk accept/reject.

#### Suggestions Spanning Multiple Blocks
When a user in `Suggesting` mode:
- Selects from the middle of Paragraph 1 across a bullet list into Paragraph 3 and presses `Backspace` or pastes 2 new paragraphs; or
- Presses `Enter` in the middle of a paragraph to split it into two paragraphs; or
- Wraps 3 paragraphs in a blockquote / converts paragraphs into a bullet list:

**Behaviour:**
1. All marks and block-level structural attributes generated by that user transaction share one **`suggestionId`**.
2. Deleted whole blocks keep a `3px` left border with diagonal hatch/muted tint and strikethrough text; newly inserted blocks carry a `3px` solid author-colored left border. Paragraph splits display a subtle inline `↵` pilcrow badge in the author's color.
3. **One single margin card** renders at the top of the affected range (`Replace 3 blocks` or `Split paragraph`), and hovering the card highlights the entire multi-block span. Accepting or rejecting resolves the entire multi-block operation atomically.

#### Suggestion Inside a Suggestion (Nested Edits)
Two cases exist, and treating them differently avoids frustrating UX:
1. **Same author editing their own unaccepted suggestion:** Mutates the suggestion **in place**. If Alice suggests inserting `"deploy on Monday"` and immediately changes `"Monday"` to `"Tuesday"` (or backspaces the whole phrase), it updates Alice's existing suggestion `S1` directly—no nested strikethrough clutter. If Alice backspaces all of `S1`, `S1` disappears automatically.
2. **Second author (`Bob`) suggesting inside `Alice`'s unaccepted insertion (`S1`):**
   - Suppose Alice suggested inserting `"ship on Tuesday"` (`S1`). Bob (in `Suggesting` mode) highlights `"Tuesday"` and types `"Thursday"`.
   - Inline rendering: `"ship on "` (Alice green underline) + `"Tuesday"` (Alice green underline + Bob blue strikethrough) + `"Thursday"` (Bob blue underline).
   - Margin UI: Bob's card (`S2`) renders **indented directly beneath** Alice's card (`S1`) with a `↳ Edit on Alice's suggestion` connector.
   - **Deterministic 4-way resolution matrix:**
     - **Accept `S2` (child) first:** Applies Bob's edit *into* `S1`. `"Tuesday"` is deleted, `"Thursday"` inherits `S1`, and `S1` now cleanly proposes `"ship on Thursday"`.
     - **Reject `S2` (child) first:** Removes Bob's deletion mark on `"Tuesday"` and deletes `"Thursday"`. `S1` reverts to `"ship on Tuesday"`.
     - **Accept `S1` (parent) while `S2` is still open:** `"ship on Tuesday"` becomes committed base text, and `S2` (`"Tuesday"` -> `"Thursday"`) promotes to a standard top-level suggestion!
     - **Reject `S1` (parent) while `S2` is still open:** Because `S2` only existed inside `S1`'s proposed insertion, rejecting `S1` removes the entire inserted span and auto-dismisses `S2` (showing a toast: *"Rejected suggestion and 1 nested edit · [Undo]"*).

---

### 2.3 Comment Thread Lifecycle

1. **Open:** Highlighting any non-empty range in `Editing`, `Suggesting`, or `Viewing` (for roles >= `Comment`) pops a compact floating pill `[💬 Comment]` (or `Mod-Alt-M`). Clicking it creates an **unsaved draft card** in the right margin and paints a temporary amber highlight. If the user clicks away with an empty input, the draft vanishes without hitting the server. Submitting persists the root comment and broadcasts it live.
2. **Reply:** Any user with `Comment`+ access can append replies (supporting inline Markdown: bold, code, links) inside the card. Focused threads expand; unfocused threads collapse middle replies (`Show 4 more replies`) when >3 messages exist.
3. **Resolve:** Clicking `[✓ Resolve]` on the card marks the thread `resolved`, removes the inline yellow text highlight (`rgba(250, 204, 21, 0.28)`), and animates the card out of the margin into the **Comment History Drawer** (`[💬 2 open · 9 resolved]` button in header).
4. **Reopen:** Opening the Comment Drawer and clicking `[Reopen]` sets status back to `open`. If the anchored text still exists in the CRDT, the highlight and margin card reappear at its exact current position. If the entire anchored range was deleted while resolved, the thread reopens in an **"Unanchored / Document-level"** slot at the top of the margin displaying the preserved original quote (`> "quoted text"` · *Original text deleted*).
5. **`@mention`:** Typing `@` in a comment or suggestion reply opens an autocomplete popover listing current doc members first, then workspace OIDC users. Selecting a user inserts `@[Name](user:uuid)`. Submitting triggers an in-app notification badge and (if SMTP is configured) an email with a deep link (`/d/{docId}#thread-{id}`) that scrolls to and pulses the thread. *(Note: `@mention` never silently grants doc permissions; if the mentioned user lacks access, the sender gets an inline prompt: `"@maya can't view this doc — [Grant Comment access] [Send anyway]"`.)*

---

### 2.4 Approval Flow ("Request Review" & Sign-Off)

**Design stance:** Include a lightweight, cryptographic-snapshot **Doc Sign-Off** bar—not a rigid state machine that locks people out of typing.

**How Sign-Off differs from Accepting Suggestions:**
| Dimension | Accepting a Suggestion | Doc-Level Sign-Off (`Approve`) |
| :--- | :--- | :--- |
| **Granularity** | Phrase or block level | Whole document at a specific version snapshot |
| **Effect on content** | Mutates the document text | Never mutates text; records an immutable attestation row |
| **Who performs it** | Document `Owner` / `Edit` authors | Nominated `Reviewers` (may have `Comment`, `Suggest`, or `Edit` role) |
| **Staleness** | Once accepted, it is part of the doc | Becomes **`Approved (outdated)`** if content changes afterward |

**Flow:**
1. An `Owner`/`Edit` clicks `[Request review]` in the top bar and selects 1–N reviewers (e.g., `@alex`, `@priya`). Doc status badge updates from `Draft` -> `In Review (0/2)`.
2. Reviewers see a sticky banner: *" Maya requested your review · [✓ Approve] [△ Request changes]"*.
3. Clicking `[✓ Approve]` automatically captures a named immutable snapshot in `doc_versions` and records `(doc_id, reviewer_id, status='approved', version_id, state_vector_hash, comment)`. When all requested reviewers approve and `open_suggestions == 0`, status flips to `✓ Approved (2/2)`.
4. If anyone subsequently edits the doc or accepts/rejects a suggestion, existing approvals remain in history but the header badge shifts to `Approved (outdated · +4 edits)` with a one-click `[Diff since approval]` link.

---

### 2.5 Wireframes of Key Screens

#### Screen 1: Main Editor (Suggesting Mode, Margin Cards, Review Banner)
```text
+------------------------------------------------------------------------------------+
| [≡]  RFC-012: Storage Engine  [In Review 1/2]     (A)(B)(+1) [Share] [🕒] [💬 3]  |
|------------------------------------------------------------------------------------|
| [B][I][S][`][🔗] | [H1][H2][•][1.][☑][⊞] || [Rich|MD]  Mode: [✎ Suggesting ▾]     |
|------------------------------------------------------------------------------------|
| ⚡ 2 suggestions pending · [↑][↓] · [✓ Accept all] [✕ Reject all]   ✓ Alex signed  |
+-------------------------------------------------------+----------------------------+
|                                                       |  ┌──────────────────────┐  |
|  # RFC-012: Storage Engine                            |  │ ● Bob · 2m ago [✓][✕]│  |
|                                                       |  │ Replace: "14" -> "16"│  |
|  ## Summary                                           |  │ ↳ Reply...           │  |
|  We will standardize on Postgres [-14-]{+16+} for     |  └──────────────────────┘  |
|  all primary homelab deployments==starting in Q3==.   |                            |
|                                       ▲               |  ┌──────────────────────┐  |
|                                   [Bob│]              |  │ 💬 Maya · 14m    [✓] │  |
|  ## Failover Strategy                                 |  │ > "starting in Q3"   │  |
|  {+Automated nightly backups use pg_dump and zstd.+}  |  │ Should @alex verify  |  |
|  {+↳ Restore drills run [-monthly-]{*weekly*}.+}      |  │ the Q2 migration?    │  |
|                                                       |  │ ──                   │  |
|                                                       |  │ Alex: Yes, on track. │  |
|                                                       |  └──────────────────────┘  |
|                                                       |  ┌──────────────────────┐  |
|                                                       |  │ ● Alice · 5m   [✓][✕]│  |
|                                                       |  │ Add paragraph        │  |
|                                                       |  │  ├─ ● Bob · 1m [✓][✕]│  |
|                                                       |  │  │  "monthly"->"weekly" |
|                                                       |  └──────────────────────┘  |
+-------------------------------------------------------+----------------------------+
  Legend: [-del-] strikethrough  {+ins+} underline  ==comment== amber highlight
```

#### Screen 2: Sharing Dialog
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

#### Screen 3: Version History & Diff View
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
|------------------------------------------------------------------------------------|
| ℹ Live Markdown view. Untouched blocks keep all 3 comments & 2 suggestions intact. |
+------------------------------------------------------------------------------------+
|  1 │ # RFC-012: Storage Engine                                                     |
|  2 │                                                                               |
|  3 │ ## Summary                                                             [💬 1] |
|  4 │ We will standardize on Postgres 14 for all primary homelab                    |
|  5 │ deployments starting in Q3.                                            [✎ 1]  |
|  6 │                                                                               |
|  7 │ ## Failover Strategy                                                   [✎ 1]  |
|  8 │ ```go                                                                         |
|  9 │ func Backup(ctx context.Context, db *sql.DB) error                            |
| 10 │ ```                                                                           |
+------------------------------------------------------------------------------------+
```

#### Screen 5: Mobile Layout (<768px Viewport)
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
| | ───                                | |      of inline suggestion/comment
| | ● Bob Chen · 2m ago       [1 of 2] | |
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
- **Responsive breakpoint (`< 768px`):** The right margin hides completely so text gets 100% width (`16px` horizontal padding, `16px` minimum font size to prevent iOS Safari auto-zoom).
- **Tap-to-inspect bottom sheet:** Tapping any highlighted comment or suggestion span opens a half-height swipeable bottom sheet with `< Prev | Next >` chevrons, full thread replies, and large `44px` touch targets for `[✓ Accept]` and `[✕ Reject]`.
- **Visual Viewport toolbar:** Using the browser `visualViewport` API, a compact formatting + mode bar (`Undo`, `Redo`, `Heading`, `List`, `Checklist`, `Comment`, `Mode`) docks flush above the software keyboard.
- **Selection conflict avoidance:** On touch devices (`pointer: coarse`), the floating `[💬 Comment]` bubble is suppressed so it never collides with the native OS `Copy / Cut / Paste` callout; users tap the `[💬]` button in the sticky keyboard bar instead.

---

## 3. The Markdown Question

### 3.1 Canonical Format Decision
**Recommendation:** The **Yjs CRDT (`Y.XmlFragment`) bound to a strict GFM-isomorphic ProseMirror schema** is the primary runtime and persistence source of truth. **GFM Markdown is a lossless structural projection** (used for live source editing, copy/paste, CLI/API access, full-text search cache, and import/export), **not** the raw underlying CRDT string.

**Why not store raw Markdown in a `Y.Text` CRDT?**
If two users concurrently edit raw Markdown characters in `Y.Text`, inline syntax delimiters frequently corrupt (`**bold` overlapping `_italic**`), GFM table pipe alignment breaks mid-keystroke, and every remote keystroke forces WYSIWYG clients to re-parse the entire Markdown AST—destroying ProseMirror node stability, cursor bookmarks, and inline suggestion marks.

**How we guarantee Markdown fidelity anyway:**
We enforce **strict schema isomorphism**: every ProseMirror node and content mark in Margin has a 1-to-1 GFM representation:
- **Blocks:** `paragraph`, `heading` (1–6), `blockquote`, `bulletList`, `orderedList`, `taskList` (`- [x]`), `codeBlock` (fenced ```` ```lang ````), `table` (GFM alignment), `horizontalRule`, `image`.
- **Marks (content):** `bold`, `italic`, `strike`, `code`, `link`.
- **Marks/Attrs (collaboration metadata):** `suggestionInsert`, `suggestionDelete`, `suggestionFormat`, `suggestionBlock`.
No custom callout boxes, font sizes, colored text, or arbitrary HTML blocks are permitted in v1.

### 3.2 How WYSIWYG and Raw Markdown Editing Coexist

1. **In Rich (WYSIWYG) Mode:** Standard Markdown input rules (`# `, `> `, `- [ ] `, ```` ```go ````, `**text**`, `[label](url)`) transform syntax on the fly as you type, and copying to clipboard puts both `text/html` and clean `text/plain` GFM on the clipboard. Pushing `Mod-V` with Markdown text parses via `@tiptap/markdown` (`prosemirror-markdown` / `marked` GFM tokenizer).
2. **In Raw Markdown ("Source") Mode (`⌘⇧M`):**
   - We do **not** spin up a second `Y.Text` CRDT (which causes split-brain divergence).
   - Instead, switching to `Markdown` mounts **CodeMirror 6** populated by serializing the current **accepted baseline** of the live `Y.Doc` to GFM, showing subtle gutter badges (`[💬 1]`, `[✎ 1]`) on lines that contain comments or pending suggestions.
   - **How edits sync back without wiping CRDT history:** Naive `editor.commands.setContent(markdown)` replaces the entire ProseMirror document, **destroying every CRDT item ID, suggestion, and comment anchor in the doc**. Margin forbids full-doc replacement. Instead, when the user edits in CodeMirror (debounced at `300ms` idle or on mode-switch/blur):
     1. Parse the updated Markdown string into a target ProseMirror `Node` tree $D_{\text{new}}$.
     2. Run a **two-level structural diff** (`prosemirror-recreate-steps` / Myers diff over top-level block hashes, followed by inline `fast-diff` character diffs inside modified blocks) against the current ProseMirror doc $D_{\text{cur}}$.
     3. Dispatch **only the minimal `ReplaceStep` / `AddMarkStep` / `RemoveMarkStep` transactions** into `y-prosemirror`.
   - **Result:** Any paragraph, heading, list item, or code block you didn't touch in CodeMirror keeps **100% of its original Yjs CRDT item IDs, suggestions, and comment anchors**. Even inside a paragraph where you fixed a typo in raw Markdown, unchanged surrounding words keep their exact CRDT item IDs!
   - Incoming remote edits from WYSIWYG collaborators update untouched blocks in CodeMirror via minimal CodeMirror `ChangeSpec` patches mapped around the user's active line.

### 3.3 What Happens to Suggestions & Comment Anchors on Round-Trips

| Scenario | Behavior for Suggestions | Behavior for Comment Anchors |
| :--- | :--- | :--- |
| **Live toggle Rich <-> Raw Markdown in-app** | Untouched blocks keep all suggestions intact. If an `Edit` user rewrites a line in Raw Markdown that contained an open suggestion, the inline diff overwrites the conflicted span and resolves/supersedes that suggestion (undoable via `Mod-Z`). `Suggest` role sees Raw Markdown as read-only (with optional CriticMarkup preview). | Untouched words keep exact `Y.RelativePosition` anchors. If the exact commented words are deleted in Raw Markdown, the comment transitions gracefully to `[Anchor deleted · "quote"]` rather than vanishing. |
| **Export -> Clean `.md` (Default)** | Exports the **accepted baseline**: committed text + unaccepted `suggestion_delete` text are included; unaccepted `suggestion_insert` text is omitted. Clean, standard GFM ready for `git commit`. | Stripped from `.md` so standard Markdown parsers stay clean. |
| **Export -> Review Bundle (`.zip` or CriticMarkup `.md`)** | CriticMarkup option serializes `{++insert++}`, `{--delete--}`, `{~~old~>new~~}`. `.zip` bundle includes `document.md` + `document.yjs` + `threads.json`. | `.zip` bundle preserves exact `threads.json` (`quote`, `line`, `offset`, `messages`); CriticMarkup option appends `{==highlighted text==}{>>Alice: comment<<}`. |
| **External `.md` file imported over an existing doc ("Upload new revision")** | Treated as a structural diff (`recreateTransform`) on top of the existing `Y.Doc` (optionally applied *as* suggestions if imported in `Suggesting` mode!). | Surviving matching sentences/paragraphs keep their `Y.RelativePosition` comment anchors; deleted sections mark threads `[Anchor deleted]`. |

---

## 4. Collaboration Model

### 4.1 CRDT Choice & Justification

**Recommendation:** **Yjs (`yjs` v13.6+) + ProseMirror (via headless Tiptap MIT extensions + `y-prosemirror` + `y-protocols`)**.

**Comparison against alternatives:**
1. **Why CRDT over Central OT (`prosemirror-collab`):**
   `prosemirror-collab` makes server authority easy in Go when everyone is online, *but* rebasing long offline edit queues across concurrent structural suggestions, maintaining `RelativePosition`-equivalent comment anchors without item IDs, and supporting per-user undo (`Mod-Z` undoing only *your* edits after 20 remote edits) requires building complex custom OT step-inverters from scratch. Yjs solves all three natively.
2. **Why Yjs over Automerge (`automerge` + `automerge-prosemirror`):**
   Automerge's Peritext rich-text implementation is strong, but Automerge ships a much heavier WASM bundle (~600 KB+ gzipped vs ~25 KB JS for Yjs), consumes substantially more memory on long histories, and has no pure-Go implementation (forcing CGo or WASM on the Go backend).
3. **Why Yjs over Loro (`loro-crdt` + `loro-prosemirror`):**
   Loro's Fugue + Peritext B-tree and native DAG versioning are state-of-the-art, *but* `loro-prosemirror` has far less production mileage on gnarly rich-text edge cases (table row splits, nested task lists) than `y-prosemirror`, requires WASM on the client, and has no pure-Go backend port. Yjs pairs mature `y-prosemirror` bindings with `github.com/reearth/ygo` in pure Go.

---

### 4.2 Representing Suggestions: In-Tree Marks & Block Attrs

We evaluate the three architectural options:
- **Rejected — Branch / Fork of the doc:** Breaks real-time Google Docs UX. Two people cannot see live redlines character-by-character in the same canvas or accept Suggestion #4 before Suggestion #1 without merge conflicts.
- **Rejected — Separate out-of-band Overlay:** Storing suggested text outside `Y.XmlFragment` and rendering it via ProseMirror `Decoration.widget` makes suggested paragraphs non-editable DOM widgets—breaking native arrow-key cursor traversal, selection across suggested + committed boundaries, IME composition, multi-block splits, and nested suggestions.
- **Chosen — In-Tree ProseMirror Marks & Node Attributes inside `Y.XmlFragment`:**
  Suggested text lives inside the primary CRDT tree, marked explicitly so `Viewing` mode, clean export, and Accept/Reject commands can project either the baseline or proposed state deterministically.

#### Exact ProseMirror / Yjs Schema Representation
1. **`suggestionInsert` Mark:**
   - Attrs: `{ id: string, authorId: string, authorName: string, createdAt: number, parentId: string | null }`
   - ProseMirror MarkSpec: **`excludes: ''`**, `inclusive: true` (when user is in `Suggesting` mode; dynamically overridden via `storedMarks` in `Editing` mode so typing next to a suggestion in `Editing` mode does *not* extend the suggestion!).
2. **`suggestionDelete` Mark:**
   - Attrs: `{ id: string, authorId: string, authorName: string, createdAt: number, parentId: string | null }`
   - ProseMirror MarkSpec: **`excludes: ''`**, `inclusive: false`.
   - *Why `excludes: ''` is critical:* By default in ProseMirror, marks exclude other instances of the *same* mark type (`excludes: 'suggestionDelete'`). Setting `excludes: ''` allows `suggestionInsert(Alice)` and `suggestionDelete(Bob)` (or overlapping formatting marks) to coexist on the exact same text node for nested suggestions!
3. **`suggestionFormat` Mark:**
   - Attrs: `{ id: string, authorId: string, op: 'add' | 'remove', markType: string, markAttrs: object }` (`excludes: ''`).
4. **`suggestionBlock` Node Attribute (on all block nodes: `paragraph`, `heading`, `listItem`, `codeBlock`, `tableRow`, etc.):**
   - Attr: `suggestion: { id: string, authorId: string, op: 'insert' | 'delete' | 'split' | 'join' | 'attr', prevAttrs?: object } | null`.
   - Grouping: When a transaction in `Suggesting` mode splits a block or inserts 3 blocks, every touched mark and `suggestionBlock` attr receives the same `id` (`sug_<ulid>`), so the UI groups them into one card and `acceptSuggestion(id)` / `rejectSuggestion(id)` walks `doc.descendants` once in a single transaction.

#### Transaction Interception (`appendTransaction` / `filterTransaction` Plugin)
When `mode === 'suggesting'`, a custom ProseMirror plugin intercepts local user transactions (`beforeinput` / `handleTextInput` / `handleKeyDown` / `transformPasted` + `replace` handler) before `y-prosemirror` observes them:
- **Insertions** receive `suggestionInsert` with a sticky `activeSuggestionId` (reused while typing contiguously within 5 seconds on adjacent positions by the same user, so typing a 10-word sentence creates **1** suggestion, not 10 character-by-character cards!).
- **Deletions** on committed text (or *another* user's `suggestionInsert`) cancel the actual `ReplaceStep` deletion, retain the underlying nodes/text, and apply `suggestionDelete` instead. Deletions on the *current user's own* `suggestionInsert` perform a real deletion so backspacing typos feels natural.

---

### 4.3 How Comment Anchors Survive Concurrent Edits

**Key Architectural Choice:** Comments are **not** stored as ProseMirror marks inside `Y.XmlFragment`. Instead, comment anchors are stored as **serialized `Y.RelativePosition` pairs** in Postgres (`comments` table) and rendered in ProseMirror via a `DecorationSet` plugin.

**Why this beats storing comments as CRDT marks:**
1. `Comment`-role users **never need write access to the Yjs CRDT**—zero risk of a commenter corrupting or mutating document content.
2. Adding, replying to, or resolving comments never pollutes `Y.UndoManager` (`Mod-Z` while typing never accidentally un-anchors a colleague's comment) and never creates noise in document version history.
3. `Y.RelativePosition` attaches directly to Yjs internal item `(ClientID, Clock)` identifiers, so concurrent insertions/deletions before, inside, or after the commented phrase move the highlight automatically with zero coordinate drift.

**Anchor Sticky Rules (`assoc`):**
- `start_rel_pos`: Created with `assoc = 0` (sticks to the first character *inside* the selection). Typing immediately *before* the highlighted phrase will not expand the highlight leftward.
- `end_rel_pos`: Created with `assoc = -1` (sticks to the last character *inside* the selection). Typing immediately *after* the highlighted phrase will not expand the highlight rightward; typing *between* start and end naturally expands the highlight.
- On every remote/local Yjs update (`tr.docChanged`), the comment plugin resolves `(start_rel_pos, end_rel_pos)` via `relativePositionToResolvedPosition(ydoc, view, relPos)` in $O(C)$ where $C$ is open comments (~5–50). If both positions collapse to the same index because every character in the range was deleted, the thread transitions to `anchor_orphaned = true` and displays its stored `quoted_text` in the top margin drawer.

---

### 4.4 Offline Editing, Reconnect, Presence, and Undo

- **Offline Editing & Reconnect:**
  - While editing an open tab, `y-indexeddb` persists incremental Yjs updates locally in IndexedDB under `margin:doc:{docId}:{userId}` (cleared automatically on explicit logout).
  - If Wi-Fi drops, a subtle pill appears in the header (`⚡ Offline — changes saved to browser`). The user can keep typing in `Editing` or `Suggesting` mode.
  - When connectivity returns, the WebSocket reconnects with exponential jitter (`500ms -> 8s`) and exchanges `SyncStep1`/`SyncStep2`, merging offline and remote edits automatically via Yjs.
  - **Role-downgrade edge case:** If the user's permission was revoked or downgraded to `View` while offline, the server rejects their `SyncStep2` push with `MsgAuthStatus(ERR_WRITE_REVOKED)`. The client freezes the offline diff, offers a one-click **`[Save my offline edits as a new doc]`** or **`[Copy Markdown diff]`**, and only then resets local state to server head—never silently dropping user work.
- **Presence (`y-protocols/awareness`):**
  - Broadcasts `{ user: { id, name, color, avatarUrl }, role, mode, cursor: { anchor, head }, activeThreadId }` (throttled to max 20 Hz / 50ms).
  - Stored strictly in Go room memory; never persisted to Postgres/SQLite. Stale peers expire after `30s` without heartbeat or immediately on WebSocket `Close`.
- **Multi-User Undo (`Y.UndoManager`):**
  - Instantiated on `ydoc.getXmlFragment('prosemirror')` with `trackedOrigins: new Set([ySyncPluginKey, suggestionCommandOrigin])` and `captureTimeout: 500`.
  - Pressing `Mod-Z` **only** rolls back CRDT items/attributes originated by the local client session:
    - If Alice types in Paragraph 1, Bob types in Paragraph 1, and Alice hits `Mod-Z`, only Alice's words revert while Bob's words stay untouched.
    - If Editor Maya clicks `Accept` on Bob's suggestion and hits `Mod-Z`, `UndoManager` restores Bob's `suggestionInsert`/`suggestionDelete` marks cleanly.

---

## 5. Backend Architecture (Go)

### 5.1 Single-Binary Service Architecture

```text
+-------------------------------------------------------------------------+
|                     Single Go Binary (`margin`)                         |
|                                                                         |
|  +-------------------+   +--------------------+   +------------------+  |
|  | Embedded SPA      |   | HTTP REST API      |   | Auth / OIDC /    |  |
|  | (`go:embed dist`) |   | (Docs, Comments,   |   | ShareLink Guard  |  |
|  |                   |   |  Links, History)   |   | (`go-oidc/v3`)   |  |
|  +---------+---------+   +---------+----------+   +--------+---------+  |
|            |                       |                       |            |
|            +-----------+-----------+-----------------------+            |
|                        v                                                |
|  +-------------------------------------------------------------------+  |
|  | RoomHub (In-Memory Map[DocID]*DocRoom)                            |  |
|  |  ┌─────────────────────────────────────────────────────────────┐  |  |
|  |  │ DocRoom Actor (1 per open doc; unloads after 5m idle)       │  |  |
|  |  │  - `*crdt.Doc` (`reearth/ygo`, `gc: false`)                 │  |  |
|  |  │  - Awareness map (ephemeral cursors/modes)                  │  |  |
|  |  │  - Connected `ClientConn` set (each with live `Role`)       │  |  |
|  |  │  - Sync validator (`Suggest` invariant checker)             │  |  |
|  |  │  - Write-behind batcher (250ms WAL flush + 200-op compact)  │  |  |
|  |  └─────────────────────────────────────────────────────────────┘  |  |
|  +---------------------------------+---------------------------------+  |
|                                    v                                    |
|  +-------------------------------------------------------------------+  |
|  | Store Interface (`internal/store`)                                |  |
|  |   ├── `postgres` (`jackc/pgx/v5`)                                 |  |
|  |   └── `sqlite`   (`modernc.org/sqlite`, WAL, `CGO_ENABLED=0`)     |  |
|  +-------------------------------------------------------------------+  |
+-------------------------------------------------------------------------+
```

---

### 5.2 How Go Deals with the Yjs CRDT: Weighing the Options

| Option | Single Binary / No CGo? | Server Compaction & Markdown Export? | Enforces `Suggest` vs `Edit` Auth? | Ops Complexity | Verdict |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **1. Pure-Go Yjs (`github.com/reearth/ygo`)** | **Yes** | **Yes** | **Yes** | **Lowest** | **PICKED** |
| **2. Rust `yrs` (`y-crdt`) via `wazero` WASM** | **Yes** | **Yes** | **Yes** | Low-Med (Rust->WASM build step) | **Fallback** |
| **3. Rust `yrs` (`yffi`) via CGo** | Single binary, **needs CGo** | Yes | Yes | Medium (breaks easy cross-compile) | Reject |
| **4. Node.js sidecar (`yjs` + `prosemirror`)** | **No** (needs Node runtime) | Yes | Yes | High (process supervision, RAM) | Reject |
| **5. Opaque binary relay** | Yes | **No** (must trust client snapshots) | **No** (`Suggest` client can forge raw edits) | Low code, **broken security** | Reject |

**Rationale for picking `github.com/reearth/ygo`:**
`reearth/ygo` is an open-source, pure-Go (`CGO_ENABLED=0`) implementation of Yjs wire-compatible with `yjs@13.x` V1/V2 update codecs, `y-protocols` sync/awareness, snapshots, and `XmlFragment`/`XmlElement`/`XmlText` types, tested via differential fuzzing against JavaScript Yjs fixtures. It gives the solo Go author idiomatic Go debugging (`pprof`, `slog`, single `go build`), server-side update compaction, server-side Markdown extraction (walking `XmlFragment` to GFM in ~300 LOC of Go), and `Suggest`-role validation.

> **Explicit Assumptions & Contingency on `reearth/ygo`:**
> 1. *Assumption:* While `reearth/ygo`'s docs confirm V1/V2 wire compatibility, `XmlFragment`/`XmlText`, and snapshots, it has a smaller production footprint than JS `yjs` or Rust `yrs`. We assume its `Xml*` transaction inspection exposes enough structural delta detail (inserted items + formatting attributes vs deleted item IDs) to validate `Suggest`-role updates without re-decoding raw update structs manually.
> 2. *Contingency:* We isolate all CRDT calls behind a small 6-method Go `CRDTEngine` interface (`Load`, `ApplyAndValidateUpdate`, `EncodeDiff`, `EncodeStateVector`, `Snapshot`, `RenderMarkdown`). If differential fuzzing in Milestone 1 uncovers an edge-case discrepancy in `ygo`, we swap in **`yrs` (`y-crdt`) compiled to `wasm32-unknown-unknown` running inside `tetratelabs/wazero`**, preserving `CGO_ENABLED=0` and the single Go binary.

---

### 5.3 WebSocket Sync Protocol

**Endpoint:** `GET /api/v1/docs/{docID}/ws` (via `github.com/coder/websocket`, max message size `1 MiB`).

Every WebSocket binary frame starts with a `lib0` `varUint` outer message type so standard `y-protocols` client code works seamlessly alongside Margin's control events:

| Outer `varUint` | Sub-type `varUint` | Direction | Payload & Purpose |
| :--- | :--- | :--- | :--- |
| **`0` (`MsgSync`)** | `0` (`SyncStep1`) | Both | `varBytes(stateVector)` — initial reconciliation request |
| **`0` (`MsgSync`)** | `1` (`SyncStep2`) | Both | `varBytes(updateV1)` — missing updates calculated from peer's state vector |
| **`0` (`MsgSync`)** | `2` (`Update`) | Both | `varBytes(updateV1)` — live incremental CRDT edit |
| **`1` (`MsgAwareness`)**| — | Both | `varBytes(awarenessUpdate)` — cursors, selections, active mode |
| **`2` (`MsgAuthStatus`)**| — | Server -> Client | UTF-8 JSON `{ role, canEdit, canSuggest, canComment, reason? }` — pushed on connect and immediately if permissions change live |
| **`3` (`MsgDocEvent`)** | — | Server -> Client | UTF-8 JSON `{ type: "comment.upserted" \| "comment.resolved" \| "approval.updated" \| "version.created", data }` — avoids polling or a second WebSocket |

*(Mutations to comments, share links, and approvals go over standard idempotent HTTP JSON `POST/PATCH` endpoints—giving clean HTTP status codes, validation errors, and CSRF/auth middleware—and the Go handler immediately broadcasts `MsgDocEvent` to the in-memory `DocRoom`.)*

---

### 5.4 Authorization Checks on Every Sync Message

Permissions are **never** checked only at WebSocket handshake time. Each `ClientConn` in `DocRoom` holds an atomic `EffectiveRole` (`Owner=5, Edit=4, Suggest=3, Comment=2, View=1, Revoked=0`) plus `ShareLinkID` and `LinkExpiresAt`.

1. **Live Revocation & Expiry:**
   - Whenever an admin revokes a share link or downgrades a member via REST API, `RoomHub.NotifyPermissionChange(docID)` updates affected `ClientConn` structs in memory immediately:
     - Revoked -> sends `MsgAuthStatus(Revoked)` and closes WebSocket (`4401`).
     - Downgraded `Edit -> View` -> updates `conn.Role = View` and sends `MsgAuthStatus(View)` (UI flips instantly to `Viewing` mode without dropping the socket).
   - On **every** incoming frame, the read loop first checks `conn.Role > Revoked && (conn.ExpiresAt.IsZero() || now.Before(conn.ExpiresAt))`.

2. **Per-Message Gate:**
   - `MsgSync / SyncStep1` (read state vector): Allowed for `View`+.
   - `MsgAwareness`: Allowed for `View`+, **server-sanitized**: the Go server decodes awareness JSON (or enforces clientID ownership) so Client A cannot spoof Client B's `user.id` or verified OIDC display name.
   - `MsgSync / SyncStep2` & `Update` (CRDT writes):
     - **`View` / `Comment`:** **Dropped immediately** at the 2-byte header check before touching `ygo`. Logs `sync.auth_violation` and sends `MsgAuthStatus`.
     - **`Edit` / `Owner`:** Applied to `DocRoom`'s `ygo.Doc` inside a write lock, validated against schema/size bounds, persisted, and broadcast.
     - **`Suggest`:** Validated via **Staging Structural Delta Check**:
       1. Decode and apply the incoming update against a shadow transaction / snapshot of the room's `ygo.Doc` (or inspect decoded V1 update structs + attribute map before commit):
       2. **Rule 1 (No raw deletions of others' content):** Update `DeleteSet` must be empty *except* for Yjs Item IDs whose existing `suggestionInsert.authorId == conn.ActorID` (allowing a suggestor to backspace their own unaccepted insertion).
       3. **Rule 2 (All inserted content must be marked as a suggestion by this actor):** Every newly inserted text/element item in the update must carry `suggestionInsert` (or `suggestionBlock` with `op: 'insert' | 'split'`) where `authorId == conn.ActorID`.
       4. **Rule 3 (Formatting changes on existing items):** May only *add* `suggestionDelete` or `suggestionFormat` with `authorId == conn.ActorID`, or remove the actor's *own* suggestion mark (self-withdraw). Cannot strip committed marks or another user's suggestion marks (which would constitute an unauthorized Accept/Reject).
       5. If any rule fails, the shadow state is discarded, the room `Doc` is untouched, an audit log entry is written, and the offending socket closes with `4403`.

---

### 5.5 Persistence: Update Log, Compaction, and `gc: false` Lifecycle

1. **Cold Room Load:** `SELECT snapshot_blob, state_vector, last_seq FROM doc_snapshots WHERE doc_id = $1` + `SELECT seq, update_blob FROM doc_updates WHERE doc_id = $1 AND seq > $last_seq ORDER BY seq ASC`. Apply snapshot + tail updates into `ygo.NewDoc(WithGC(false))`. Typical load time: `< 5ms`.
2. **Hot Write Path:** Accepted updates are broadcast to connected peers immediately (`< 1ms` in-process fan-out) and appended to a per-room write batcher that flushes to `doc_updates` every `250ms` (or immediately on `64 KiB` / client disconnect).
3. **Rolling Compaction:** After `200` appended updates, on `5 minutes` elapsed with dirty updates, or on room unload:
   - Inside a DB transaction, serialize `EncodeStateAsUpdateV1(doc)` -> insert/upsert `doc_snapshots` with `last_seq`, delete `doc_updates WHERE doc_id = $1 AND seq <= $last_seq`, render clean baseline Markdown -> update `docs.content_md`, `docs.search_tsv`, and sync open `suggestions` metadata rows.
4. **Solving `gc: false` Long-Term Growth:**
   - Keeping `gc: false` on active docs enables native `Y.Snapshot` author-attributed diffs.
   - In addition, every row in `doc_versions` stores **both** `y_snapshot BYTEA` **and** `zstd`-compressed `prosemirror_json BYTEA` + `content_md TEXT` (~3–15 KB per version). If an ancient document ever exceeds a `10 MiB` CRDT snapshot threshold, a background/admin maintenance job can re-instantiate the doc with `gc: true` while **preserving 100% of historical `doc_versions` diffs and restores** via `prosemirror_json`!

---

### 5.6 Database Schema (PostgreSQL DDL + SQLite Notes)

```sql
-- 1. Users (OIDC identities + optional local bootstrap admin)
CREATE TABLE users (
    id              UUID PRIMARY KEY,
    oidc_issuer     TEXT,
    oidc_subject    TEXT,
    email           TEXT NOT NULL UNIQUE,
    display_name    TEXT NOT NULL,
    avatar_url      TEXT,
    color_index     SMALLINT NOT NULL DEFAULT 0, -- 0..7 palette
    is_instance_admin BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash   TEXT,                        -- NULL for pure OIDC users
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at    TIMESTAMPTZ,
    UNIQUE (oidc_issuer, oidc_subject)
);

-- 2. Documents
CREATE TABLE docs (
    id              UUID PRIMARY KEY,
    slug            TEXT NOT NULL UNIQUE,        -- short URL-safe NanoID + optional readable slug
    title           TEXT NOT NULL DEFAULT 'Untitled',
    owner_id        UUID NOT NULL REFERENCES users(id),
    review_status   TEXT NOT NULL DEFAULT 'draft'
                    CHECK (review_status IN ('draft', 'in_review', 'approved', 'changes_requested')),
    content_md      TEXT NOT NULL DEFAULT '',    -- async projection of accepted baseline
    search_tsv      TSVECTOR GENERATED ALWAYS AS (
                        setweight(to_tsvector('english', coalesce(title, '')), 'A') ||
                        setweight(to_tsvector('english', coalesce(content_md, '')), 'B')
                    ) STORED,
    open_suggestions_count INT NOT NULL DEFAULT 0,
    open_comments_count    INT NOT NULL DEFAULT 0,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    trashed_at      TIMESTAMPTZ                  -- soft-delete for retention window
);
CREATE INDEX idx_docs_search ON docs USING GIN (search_tsv) WHERE trashed_at IS NULL;
CREATE INDEX idx_docs_owner  ON docs (owner_id, updated_at DESC) WHERE trashed_at IS NULL;

-- 3. Explicit Document Members
CREATE TABLE doc_members (
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role            TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit', 'owner')),
    added_by        UUID REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, user_id)
);

-- 4. Capability Share Links
CREATE TABLE share_links (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    label               TEXT NOT NULL DEFAULT '',
    token_hash          BYTEA NOT NULL UNIQUE,   -- SHA-256(raw 192-bit base62 token); raw token NEVER stored
    role                TEXT NOT NULL CHECK (role IN ('view', 'comment', 'suggest', 'edit')),
    require_login       BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash       TEXT,                    -- optional Argon2id link password
    expires_at          TIMESTAMPTZ,
    max_uses            INT,
    use_count           INT NOT NULL DEFAULT 0,
    created_by          UUID NOT NULL REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at          TIMESTAMPTZ
);
CREATE INDEX idx_share_links_doc ON share_links (doc_id) WHERE revoked_at IS NULL;

-- 5. CRDT Persistence: Snapshots + Incremental Update WAL
CREATE TABLE doc_snapshots (
    doc_id          UUID PRIMARY KEY REFERENCES docs(id) ON DELETE CASCADE,
    last_seq        BIGINT NOT NULL DEFAULT 0,
    state_vector    BYTEA NOT NULL,
    snapshot_blob   BYTEA NOT NULL,              -- Yjs V1 merged update (gc: false)
    byte_size       INT NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE doc_updates (
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    seq             BIGINT GENERATED ALWAYS AS IDENTITY,
    actor_user_id   UUID REFERENCES users(id),
    actor_link_id   UUID REFERENCES share_links(id),
    update_blob     BYTEA NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (doc_id, seq)
);

-- 6. Suggestions Metadata Projection + Discussion Replies
-- (Inline redline spans live in the CRDT; this table indexes active/resolved suggestions
--  for dashboard counts, author ownership verification, and suggestion reply threads.)
CREATE TABLE suggestions (
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    id              TEXT NOT NULL,               -- matches mark/node `suggestion.id` in CRDT
    parent_id       TEXT,                        -- non-null for nested suggestion-in-suggestion
    author_user_id  UUID REFERENCES users(id),
    author_name     TEXT NOT NULL,
    status          TEXT NOT NULL DEFAULT 'open'
                    CHECK (status IN ('open', 'accepted', 'rejected', 'superseded')),
    summary_text    TEXT NOT NULL DEFAULT '',
    resolved_by     UUID REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at     TIMESTAMPTZ,
    PRIMARY KEY (doc_id, id)
);

-- 7. Comments & Threaded Messages
CREATE TABLE comments (
    id                  UUID PRIMARY KEY,
    doc_id              UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    suggestion_id       TEXT,                    -- NULL for standard range comment; set if reply on suggestion card
    start_rel_pos       BYTEA,                   -- Y.encodeRelativePosition (assoc = 0)
    end_rel_pos         BYTEA,                   -- Y.encodeRelativePosition (assoc = -1)
    quoted_text         TEXT NOT NULL DEFAULT '',
    anchor_orphaned     BOOLEAN NOT NULL DEFAULT FALSE,
    status              TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved')),
    created_by_user_id  UUID REFERENCES users(id),
    created_by_name     TEXT NOT NULL,
    resolved_by_user_id UUID REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at         TIMESTAMPTZ
);
CREATE INDEX idx_comments_doc ON comments (doc_id, status);

CREATE TABLE comment_messages (
    id              UUID PRIMARY KEY,
    comment_id      UUID NOT NULL REFERENCES comments(id) ON DELETE CASCADE,
    author_user_id  UUID REFERENCES users(id),
    author_name     TEXT NOT NULL,
    body_md         TEXT NOT NULL,
    mentions        UUID[] NOT NULL DEFAULT '{}', -- JSON array TEXT in SQLite
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    edited_at       TIMESTAMPTZ
);

-- 8. Version History & Doc Sign-Off Approvals
CREATE TABLE doc_versions (
    id              UUID PRIMARY KEY,
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    version_num     INT NOT NULL,
    label           TEXT,                        -- NULL for auto-session; set for named milestones
    kind            TEXT NOT NULL CHECK (kind IN ('auto', 'manual', 'approval', 'restore', 'import')),
    state_vector    BYTEA NOT NULL,
    y_snapshot      BYTEA NOT NULL,              -- Y.encodeSnapshot for CRDT author-colored diff
    pm_json_zstd    BYTEA NOT NULL,              -- zstd-compressed ProseMirror JSON (GC-proof fallback)
    content_md_zstd BYTEA NOT NULL,              -- zstd-compressed clean Markdown
    authors_summary JSONB NOT NULL DEFAULT '[]', -- [{id, name, additions, deletions}]
    created_by      UUID REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (doc_id, version_num)
);

CREATE TABLE doc_approvals (
    id              UUID PRIMARY KEY,
    doc_id          UUID NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
    reviewer_id     UUID NOT NULL REFERENCES users(id),
    requested_by    UUID NOT NULL REFERENCES users(id),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'changes_requested')),
    version_id      UUID REFERENCES doc_versions(id), -- exact snapshot attested on approval
    note            TEXT,
    requested_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at      TIMESTAMPTZ,
    UNIQUE (doc_id, reviewer_id)
);

-- 9. Append-Only Audit Log
CREATE TABLE audit_logs (
    id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    occurred_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor_user_id   UUID REFERENCES users(id) ON DELETE SET NULL,
    actor_link_id   UUID REFERENCES share_links(id) ON DELETE SET NULL,
    actor_anon_id   TEXT,
    ip_addr         TEXT,
    user_agent      TEXT,
    doc_id          UUID,                        -- intentionally untied FK so audit survives hard-delete
    action          TEXT NOT NULL,               -- e.g. 'doc.open', 'share_link.create', 'sync.auth_violation'
    metadata        JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX idx_audit_doc_time ON audit_logs (doc_id, occurred_at DESC);
CREATE INDEX idx_audit_time     ON audit_logs (occurred_at DESC);
```

**SQLite Local/Homelab Compatibility (`modernc.org/sqlite`):**
- Runs with `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;` and a single writer connection pool + concurrent reader pool.
- `UUID` maps to `TEXT` (UUIDv7 for B-tree locality), `BYTEA` -> `BLOB`, `JSONB`/`UUID[]` -> `TEXT` JSON, and Postgres `TSVECTOR` maps to an SQLite `FTS5` virtual table (`docs_fts`) behind `store.SearchDocs(ctx, userID, query)`.

---

## 6. Security & Enterprise Essentials

1. **OIDC Sign-In:**
   - Standard Authorization Code Flow with mandatory **PKCE (`S256`)**, `state`, and `nonce` verification via `github.com/coreos/go-oidc/v3`.
   - Configured via four env vars: `OIDC_ISSUER_URL`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, `APP_PUBLIC_URL` (optional `OIDC_ALLOWED_GROUPS` claim filter so a homelab operator can restrict login to an Authentik/Keycloak `margin-users` group).
   - Sessions use a `256-bit` random ID stored hashed in a `sessions` table and set via `__Host-margin_session` (`HttpOnly; Secure; SameSite=Lax; Path=/`), `14-day` sliding TTL, instant server-side logout/revocation.
   - Break-glass local admin account (`LOCAL_ADMIN_EMAIL` / password) is optional and disabled automatically when `AUTH_DISABLE_LOCAL=true`.

2. **Share-Link Token Security & Anti-Leakage:**
   - Raw link format: `https://docs.example.com/s/sl_<32-char-base62>` (`~190 bits` entropy from `crypto/rand`).
   - Only `SHA-256(raw_token)` is stored in `share_links.token_hash`.
   - **Preventing Referer / URL History Leaks:** Hitting `/s/sl_...` validates the token hash, checks `expires_at`, `revoked_at`, `max_uses`, and optional password/OIDC login, then issues a **doc-scoped `HttpOnly` capability cookie** (`__Host-margin_cap_{docId}`) and **303-redirects to `/d/{slug}`** (stripping the secret token from the browser URL bar so clicking external links or taking screenshots never leaks the capability secret; clicking `[Copy link]` for a share link copies the original `/s/...` URL only for users permitted to view share links, or reconstructs via a fresh link—wait: to allow guests to re-bookmark or copy the link they opened while still protecting external `Referer` leaks, `/d/{slug}` sets `Referrer-Policy: no-referrer` globally, AND `/s/{token}` swaps to `/d/{slug}` while storing the share URL only in `sessionStorage` for a `[Copy share link]` button if desired).
   - **Effective Role Precedence:** If a signed-in user opens a `Suggest` share link on a doc where they only had `View` membership, effective role is `MAX(member_role, valid_link_role)`.

3. **Content & XSS Hardening:**
   - Strict CSP: `default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self' wss:; object-src 'none'; frame-ancestors 'none'`.
   - Raw inline HTML tags in imported Markdown are stripped/escaped as literal code—never rendered as raw DOM.
   - Uploaded attachments (images) are stored by SHA-256 content hash outside webroot, served from `/attachments/{id}` with `X-Content-Type-Options: nosniff` and `Content-Security-Policy: sandbox` (blocking embedded SVG script execution).

4. **Audit Log, Export, Retention & Backups:**
   - **Audit Log:** Captures auth logins, failed logins, doc creation/deletion/restore, permission changes, share-link creation/use/revocation, exports, sign-offs, and rejected WebSocket sync violations. Viewable per-doc by `Owner` and instance-wide by `Admin`, exportable as JSONL/CSV.
   - **Export:** Per-doc `.md` (clean or CriticMarkup) and `.zip` (Markdown + attachments + JSON comments/versions). Instance-level CLI/Admin `margin export-all --out takeout.tar.zst` exports every doc as clean `.md` + metadata JSON so you are **never locked into Margin**.
   - **Retention:** Trashed docs soft-delete for `TRASH_RETENTION_DAYS` (default `30`), then hard-purge via daily background ticker. Audit logs prune after `AUDIT_RETENTION_DAYS` (default `365`, `0` = keep forever).
   - **Backups:** Built-in `margin backup --out /backups/margin-2026-11-20.tar.zst`:
     - For SQLite: executes online non-blocking `VACUUM INTO '/tmp/snap.db'`.
     - For Postgres: streams logical dump via `pg_dump --format=custom` (or native table stream) + attachments directory + backup manifest with SHA-256 checksums.
     - Single-command `margin restore /backups/margin-2026-11-20.tar.zst` verified in CI.

5. **Deliberately Missing from v1:**
   - SAML 2.0 (use Dex/Keycloak/Authentik as OIDC bridge if SAML is needed)
   - SCIM 2.0 automated user/group deprovisioning
   - End-to-End Encryption (E2EE) / zero-knowledge storage
   - Customer-Managed Encryption Keys (KMS / Vault envelope encryption)
   - Data Loss Prevention (DLP) regex scanning & watermarking
   - Section-level or comment-level private ACLs within a single document
   - Multi-region / multi-replica active-active clustering

---

## 7. Risks and Hard Problems (Ranked)

| Rank | Hard Problem | Why It Fails in Practice | Concrete Mitigation |
| :---: | :--- | :--- | :--- |
| **1** | **Suggesting mode across complex ProseMirror block boundaries** (splitting lists, deleting table rows, pasting multi-block selections, cursor stickiness at mark edges) | Inline insertions/deletions are easy (~200 LOC); structural edits (`Enter` inside a list item, deleting across a heading + paragraph, backspacing at a paragraph boundary) easily corrupt ProseMirror schemas or split one user action into 6 broken margin cards. | 1. Constrain v1 table suggestions: cell text edits track character-by-character; whole row/column add/delete uses a block `suggestion` attr on `tableRow`/`tableCell`.<br>2. Handle `Enter`, `Backspace` at block start, `Delete` at block end, and `Paste` via explicit ProseMirror command overrides in Suggesting mode rather than trying to reverse-engineer arbitrary post-hoc `ReplaceAroundStep`s.<br>3. Build a deterministic headless ProseMirror property-test suite covering 40+ structural + nested suggestion sequences before building UI polish. |
| **2** | **Go CRDT (`reearth/ygo`) subtle parity bugs vs JS `yjs` + `Suggest`-role validation accuracy** | A rare RLE varint or `XmlElement` split bug between JS `yjs` and Go `ygo` can cause document divergence or false-positive rejections on `Suggest` updates. | 1. Pin client `yjs` minor version (`13.6.x`) and force V1 update encoding over the wire.<br>2. Run a CI differential fuzzer (Node `yjs` + `y-prosemirror` generating 10,000 random multi-peer edit/suggestion traces -> replayed through Go `ygo` -> asserting byte-identical `EncodeStateAsUpdate` state).<br>3. Keep `CRDTEngine` interface thin so `yrs` (`y-crdt`) via `wazero` WASM is a 2-day drop-in fallback. |
| **3** | **Raw Markdown <-> WYSIWYG edits destroying CRDT anchors** | Calling `setContent(parsedMd)` creates brand-new CRDT items for the whole doc, instantly orphaning every comment anchor and wiping every pending suggestion. | Never replace the root fragment. Use two-tier structural diffing (block hash matching + inline `fast-diff` inside changed blocks) emitting minimal ProseMirror steps, and lock Raw Markdown to read-only for `Suggest`-only users. |
| **4** | **`gc: false` CRDT memory & load-time growth on long-lived docs** | Disabling Yjs GC to support `Y.Snapshot` retains tombstones for every deleted character forever; a heavily rewritten changelog doc can hit several MB after 100k+ keystrokes. | 1. Store compressed `pm_json_zstd` + `content_md_zstd` on every `doc_versions` row.<br>2. Expose document byte size metrics; if a doc's compacted snapshot exceeds `10 MiB`, allow `Owner` (or background job on idle) to run tombstones GC compaction while keeping all prior `doc_versions` viewable/restorable from `pm_json_zstd`. |
| **5** | **Right-margin card layout thrashing ("Google Docs gutter physics")** | 30 comments/suggestions anchored to nearby lines overlap vertically or trigger expensive `getBoundingClientRect()` reflow loops at 60fps while someone types above them. | Compute anchor `top` offsets strictly inside a single batched `requestAnimationFrame` read pass on `ResizeObserver` / transaction settle, run a pure arithmetic 1D non-overlapping interval solver (`minGap = 8px`, anchored around the currently focused card), and position cards via CSS `transform: translateY(...)` only. |
| **6** | **Offline edits colliding with permission revocation or a version restore** | A user edits offline on a train; meanwhile an admin revokes their link or restores v3. Reconnecting blindly either loses the offline user's work or overwrites the intentional restore. | Server stamps a monotonic `restore_epoch` on `docs` when a hard restore occurs and checks role on `SyncStep2`. On mismatch/revocation, server rejects automatic merge and client prompts *"Save your offline edits as a copy / View diff"*. |
| **7** | **Postgres vs SQLite behavioral drift** | Maintaining two SQL engines as a solo Go dev can cause subtle transaction-locking (`SQLITE_BUSY`) or search differences. | Keep SQL to portable ANSI queries behind a ~20-method Go `Store` interface; run every single integration test in CI parameterized across both embedded `modernc.org/sqlite` and ephemeral Postgres. |

---

## 8. Implementation Plan (Small, Independently Verifiable Milestones)

### Milestone 1: Two Browsers Edit the Same Doc Live (In-Memory)
- **Scope:** Go binary serving embedded Vite + React + Tiptap (MIT GFM schema) SPA; `coder/websocket` + `reearth/ygo` in-memory `DocRoom`; `y-protocols` sync + awareness (colored cursors & presence avatars); CI differential test verifying `yjs` <-> `ygo` state convergence.
- **Verifiable check:** Open `http://localhost:8080/d/test` in Chrome and Firefox side-by-side. Type headings, lists, code blocks, and tables simultaneously; see live cursors, disconnect one tab in DevTools (`Offline`), type in both, reconnect, and verify identical converged DOM and `Mod-Z` undoing only that tab's edits.

### Milestone 2: Persistence (Postgres + SQLite), Compaction & Dashboard
- **Scope:** Implement `Store` for SQLite (`modernc.org/sqlite`) and Postgres (`pgx/v5`); `doc_updates` WAL batching + `doc_snapshots` rolling compaction + server-side `XmlFragment -> Markdown` projection + FTS search; basic document list, create, rename, trash.
- **Verifiable check:** Type 500 edits across two browsers, `kill -9` the Go binary, restart it, reload browsers, and verify zero lost characters, `<10ms` room load from compacted snapshot, and full-text search matching doc body.

### Milestone 3: OIDC Sign-In, Roles, Share Links & Sync Authorization
- **Scope:** `coreos/go-oidc/v3` PKCE login + local bootstrap admin; Sharing Dialog (`doc_members` + `share_links` with SHA-256 hashed tokens, expiry, `require_login`); `MsgAuthStatus` live role push; WebSocket frame gate blocking `View`/`Comment` CRDT writes; `audit_logs` table.
- **Verifiable check:** Sign in via Pocket ID / Authentik (or test OIDC IdP), generate a `View` link with 1-hour expiry, open in incognito: verify read-only UI, attempt to inject a forged `MsgSync/Update` binary frame over WebSocket in a test script, and confirm the server drops it and logs `sync.auth_violation`. Revoke the link and see the incognito tab disconnect immediately.

### Milestone 4: Anchored Margin Comments & `@mentions`
- **Scope:** `Y.RelativePosition` encoding (`assoc 0 / -1`); `comments` + `comment_messages` REST endpoints + `MsgDocEvent` live broadcast; ProseMirror `DecorationSet` highlight plugin; collision-free right-margin layout solver; open/reply/resolve/reopen drawer; `@mention` autocomplete; mobile bottom-sheet comment drawer.
- **Verifiable check:** User A (`Comment` link) highlights three words in Paragraph 2 and posts a comment mentioning `@userB`. User B types two new paragraphs above Paragraph 2 and edits words on the same line: verify the yellow highlight stays glued to the exact three words, resolving hides it, deleting the whole paragraph moves the comment cleanly to *"Original text deleted"*, and reopening restores it.

### Milestone 5: Suggesting Mode — Inline Redlines & Accept/Reject
- **Scope:** Mode switcher (`Editing` / `Suggesting` / `Viewing`); `suggestionInsert`, `suggestionDelete`, `suggestionFormat` marks (`excludes: ''`); transaction interceptor plugin; margin suggestion cards with Accept, Reject, Accept All, Reject All, and reply threads; `Viewing` clean-baseline projection.
- **Verifiable check:** User B switches to `Suggesting` and edits five sentences (insertions, deletions, replacements, bolding). User C (`Viewing`) sees clean un-edited text. User A (`Editing`) clicks `Accept` on two cards, `Reject` on one, `Accept all` on the remaining two, then presses `Mod-Z` once to undo `Accept all`.

### Milestone 6: Multi-Block Suggestions, Nested Suggestions & Server `Suggest` Guard
- **Scope:** `suggestionBlock` node attributes + group IDs for paragraph splits/joins, multi-paragraph pastes, list items, and table rows; nested suggestion parent-child resolution matrix (all 4 accept/reject orderings); Go `ygo` structural delta validator enforcing `Suggest`-role invariants on the server.
- **Verifiable check:** Alice (`Suggest` role) suggests inserting a 2-paragraph section; Bob (`Suggest` role) suggests changing a word inside Alice's unaccepted paragraph. Verify all 4 accept/reject orders produce valid schema states. Run a malicious client test with a `Suggest` token attempting to send an unmarked CRDT deletion of existing doc text and verify the Go server rejects the frame with `4403`.

### Milestone 7: Coexisting Raw Markdown Mode & Import/Export
- **Scope:** CodeMirror 6 raw Markdown toggle (`⌘⇧M`); two-level AST/character diff (`recreateTransform` + `fast-diff`) patching live `Y.Doc` without resetting unchanged nodes; `.md` import, clean `.md` export, CriticMarkup `.md` export, and `.zip` review bundle export.
- **Verifiable check:** Create a doc with 3 paragraphs, attach comments and suggestions to Paragraphs 1 and 3, switch to Raw Markdown mode, edit Paragraph 2 and fix one word in Paragraph 1, switch back to Rich mode: verify all comments and suggestions in Paragraphs 1 and 3 remain anchored at their exact words. Export clean `.md` and verify valid CommonMark/GFM output.

### Milestone 8: Version History, Author Diffs, Sign-Off Approvals & Backup CLI
- **Scope:** Auto-session + named `doc_versions` (`y_snapshot` + `pm_json_zstd`); History timeline UI with inline author-colored diff and non-destructive `Restore version`; `Request review` / `Approve` workflow with stale-approval detection (`Diff since approval`); `margin backup` and `margin restore` CLI commands + retention janitor.
- **Verifiable check:** Request review from Alex; Alex clicks `Approve` (badge shows `✓ Approved`); Maya edits a line (badge updates to `Approved (outdated · +1 edit)` with working diff link); Maya restores an earlier version (creates forward version `v9`); run `margin backup` and `margin restore` into a fresh empty Postgres/SQLite instance and verify every doc, comment, version, and audit log entry is intact.
