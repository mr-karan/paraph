# Paraph: Design Direction & UI System Specification

**Direction:** *Editorial Proof*
**Target Viewports:** Desktop `1440×900` (primary), Tablet `>= 1024px`, Mobile `< 768px` (`390×844` reference)
**Reference Mock-up:** `docs/mockups/final/index.html`

---

## 1. Visual Philosophy

Paraph is a self-hosted, real-time collaborative Markdown editor built on Rust, Loro, and ProseMirror. Looking good is the top product requirement.

*Editorial Proof* rejects skeuomorphic office ribbons and floating A4 sheets on grey chrome. Instead, it treats a technical document like a calm monograph galley proof paired with modern engineering precision (Linear, iA Writer, Craft):

1. **Continuous reading sheet:** Prose lives on a warm, glare-free reading leaf (`700px` measure) flanked by a `336px` Marginalia Rail separated by a single `1px` editorial rule.
2. **Optical alignment over stacked sidebars:** Suggestion and comment cards anchor directly to the vertical line of their inline prose span via a collision-avoiding 1D layout solver and a `16px` horizontal tick meeting the rail rule.
3. **Calm hierarchy:** Color is reserved for authorship, active review status, and primary actions. Chrome stays quiet in warm alabaster (Light) and deep carbon inkwell (Dark).
4. **Zero UI clutter:** Controls speak for themselves. Do not add explanatory helper sentences, taglines, or redundant subtitles under obvious headers and buttons.

---

## 2. Brand Mark

The name **Paraph** refers to the flourish after a signature that attests a reviewed document, and it shares its root with *paragraph*.

The brand mark is a `20×20` inline SVG combining a clean pilcrow/paragraph stem with a single sweeping paraph flourish in the signature operational accent (`--accent`):

```xml
<symbol id="icon-paraph" viewBox="0 0 20 20" fill="none">
  <!-- Paragraph stem & bowl -->
  <path d="M9.5 3.5H14.5M11.5 3.5V13.5M14.5 3.5V13.5"
        stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M9.5 3.5C7.1 3.5 5.4 5.0 5.4 7.1C5.4 9.2 7.1 10.6 9.5 10.6H11.5"
        stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>
  <!-- Signature paraph flourish -->
  <path d="M3.5 16.4C6.8 14.9 11.4 14.8 16.5 16.1"
        stroke="var(--accent)" stroke-width="1.75" stroke-linecap="round"/>
</symbol>
```

- Minimum size: `18×18px`.
- Wordmark lockup: `Plus Jakarta Sans`, `600` weight, `13.5px`, `-0.015em` tracking, paired with `8px` gap.

---

## 3. Typography System

Google Fonts is the only external asset in the mock-up and may be self-hosted as WOFF2 inside the embedded SPA bundle in production.

| Role | Typeface | Weights | Size / Line-Height | OpenType & Rendering |
| :--- | :--- | :--- | :--- | :--- |
| **Document Prose** | `Newsreader` | `400`, `500`, `600`, `400i` | `16.5px` / `1.70` (`28px`) | `font-optical-sizing: auto` |
| **Document H1** | `Newsreader` | `600` | `28px` / `1.22` (`-0.02em`) | `font-optical-sizing: auto` |
| **Document H2** | `Newsreader` | `600` | `19.5px` / `1.32` (`-0.015em`) | Paired with mono section index |
| **UI Chrome & Cards** | `Plus Jakarta Sans` | `400`, `500`, `600`, `700` | `12px` to `13.5px` / `1.45` | `font-variant-numeric: tabular-nums` on counts, dates, tables |
| **Code & Raw Markdown** | `JetBrains Mono` | `400`, `500`, `400i` | `12.5px` / `1.56` | `font-variant-ligatures: none` (unambiguous GFM/Rust syntax) |

### Reading Measure Rules
- Desktop reading measure: `700px` max-width (`--reading-width: 700px`) inside a `780px` reading column (`40px` horizontal padding on each side).
- Mobile reading measure: full width minus `16px` horizontal padding (`358px` on a `390px` phone) at `16px` / `1.60` line-height.

---

## 4. Color Tokens (Light & Dark Themes)

All colors are defined as CSS custom properties on `:root` (`[data-theme="light"]`) and `[data-theme="dark"]`. Contrast ratios are verified against `--bg-page` (`#FBF9F5` light, `#15181D` dark).

### 4.1 Surface, Ink & Brand Tokens

| Token | Light ("Warm Vellum") | Dark ("Deep Carbon Inkwell") | Purpose / Contrast |
| :--- | :--- | :--- | :--- |
| `--bg-proto` | `#18191C` | `#090A0C` | Prototype switcher strip |
| `--bg-app` | `#F3F0E8` | `#0E1013` | Outer workspace & Marginalia Rail |
| `--bg-page` | `#FBF9F5` | `#15181D` | Continuous reading sheet & headers |
| `--bg-surface` | `#FFFFFF` | `#1C2027` | Margin cards, popovers, modals |
| `--bg-subtle` | `#ECE8DF` | `#242933` | Segmented wells, tags, table headers |
| `--bg-hover` | `#E4DFD4` | `#2C323F` | Interactive hover wells |
| `--bg-code` | `#F4F1EA` | `#111419` | Fenced code blocks & inline code |
| `--bg-review-bar` | `#F6F3EC` | `#181C22` | Pending-suggestions review strip |
| `--bg-scrim` | `rgba(20, 22, 26, 0.34)` | `rgba(6, 7, 10, 0.62)` | Modal backdrop with `blur(3px)` |
| `--border-subtle` | `#E2DDD3` | `#272C37` | Hairline rules, card borders |
| `--border-strong` | `#CBC4B6` | `#383F4E` | Inputs, hover borders, modal frame |
| `--ink-primary` | `#181715` | `#ECEAE4` | Primary prose & UI (`17.2:1` L / `14.4:1` D, AAA) |
| `--ink-secondary` | `#4F4C46` | `#A6A8B2` | Secondary labels & metadata (`8.1:1` L / `7.2:1` D, AAA) |
| `--ink-tertiary` | `#68645B` | `#878A96` | Muted metadata & line numbers (`5.6:1` L / `4.9:1` D, AA) |
| `--accent` | `#1E5C50` | `#42B39C` | Primary operational accent: Deep Forest Pine (L) / Soft Verdigris (D) (`7.5:1` L / `7.7:1` D) |
| `--accent-hover` | `#16483E` | `#56C5AE` | Primary button hover |
| `--accent-fg` | `#FFFFFF` | `#0C1715` | Text on `--accent` buttons (`7.9:1` L / `10.1:1` D) |
| `--accent-tint` | `rgba(30, 92, 80, 0.10)` | `rgba(66, 179, 156, 0.14)` | Active icon/pill fill |
| `--accent-border` | `rgba(30, 92, 80, 0.30)` | `rgba(66, 179, 156, 0.36)` | Active mode ring |

### 4.2 Semantic Status & Comment Highlight Tokens

| Token | Light | Dark | Purpose |
| :--- | :--- | :--- | :--- |
| `--status-ok-fg` | `#0E6B4D` | `#4AD3A4` | Approved, Accept actions |
| `--status-ok-bg` | `rgba(14, 107, 77, 0.11)` | `rgba(74, 211, 164, 0.14)` | Approved badge fill |
| `--status-ok-bd` | `rgba(14, 107, 77, 0.28)` | `rgba(74, 211, 164, 0.32)` | Approved badge border |
| `--status-warn-fg` | `#934D04` | `#F4AF54` | In review, Outdated approval |
| `--status-warn-bg` | `rgba(180, 105, 8, 0.12)` | `rgba(244, 175, 84, 0.15)` | Review badge fill |
| `--status-warn-bd` | `rgba(147, 77, 4, 0.28)` | `rgba(244, 175, 84, 0.32)` | Review badge border |
| `--status-danger-fg` | `#B4341B` | `#FF8875` | Reject, Revoke, Changes requested |
| `--status-danger-bg` | `rgba(180, 52, 27, 0.11)` | `rgba(255, 136, 117, 0.15)` | Danger fill |
| `--status-danger-bd` | `rgba(180, 52, 27, 0.28)` | `rgba(255, 136, 117, 0.34)` | Danger border |
| `--comment-bg` | `rgba(234, 179, 8, 0.20)` | `rgba(245, 184, 46, 0.17)` | Inline comment anchor fill |
| `--comment-bg-focus` | `rgba(234, 179, 8, 0.38)` | `rgba(245, 184, 46, 0.32)` | Focused comment anchor fill |
| `--comment-bd` | `#B77E06` | `#E5A922` | Comment underline & card accent bar |
| `--comment-fg` | `#7A5102` | `#F5C451` | Comment gutter badge text |

### 4.3 The 8 WCAG AA Author Palettes

Each collaborator (or guest share-link session) is deterministically mapped to one of 8 palettes (`a1`..`a8`) by hashing their user/session ID. Every foreground passes WCAG AA (`>= 4.5:1`, target `>= 5.8:1`) against `--bg-page` in both themes.

| Slot | Palette Name | Demo User | Light `--aN-fg` (vs `#FBF9F5`) | Light `--aN-bg` | Dark `--aN-fg` (vs `#15181D`) | Dark `--aN-bg` | Avatar Fill (`#FFF` text) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `a1` | **Emerald** | Alice Park | `#0E6B4D` (`6.1:1`) | `rgba(14,107,77,0.12)` | `#4AD3A4` (`9.6:1`) | `rgba(74,211,164,0.15)` | `#0F7252` |
| `a2` | **Cobalt** | Bob Chen | `#1A54B2` (`7.0:1`) | `rgba(26,84,178,0.12)` | `#72A8FF` (`7.4:1`) | `rgba(114,168,255,0.16)` | `#1E5BBF` |
| `a3` | **Amber** | Maya Lin | `#934D04` (`5.9:1`) | `rgba(147,77,4,0.12)` | `#F4AF54` (`9.5:1`) | `rgba(244,175,84,0.16)` | `#A35708` |
| `a4` | **Berry** | Alex Rivera | `#9D2457` (`6.8:1`) | `rgba(157,36,87,0.12)` | `#F27BAD` (`6.9:1`) | `rgba(242,123,173,0.16)` | `#A8285E` |
| `a5` | **Violet** | Priya Nair | `#5E3BC4` (`6.7:1`) | `rgba(94,59,196,0.12)` | `#B298FF` (`7.3:1`) | `rgba(178,152,255,0.16)` | `#6642CF` |
| `a6` | **Teal** | Samir Okafor | `#0C6670` (`6.2:1`) | `rgba(12,102,112,0.12)` | `#4DD0DC` (`9.7:1`) | `rgba(77,208,220,0.15)` | `#0E717C` |
| `a7` | **Coral** | Elena Rostova | `#B4341B` (`5.9:1`) | `rgba(180,52,27,0.12)` | `#FF8875` (`7.5:1`) | `rgba(255,136,117,0.16)` | `#BE3B22` |
| `a8` | **Slate** | Jonas Lind | `#475569` (`7.2:1`) | `rgba(71,85,105,0.12)` | `#A0B2C8` (`8.3:1`) | `rgba(160,178,200,0.17)` | `#4D5D73` |

In Dark mode, remote cursor name flags (`.cursor-flag`) render dark ink (`#0E1013`) on the bright `--aN-fg` pill background (`7:1` to `10:1` contrast) rather than white on pastel.

---

## 5. Spacing, Radii & Elevation

- **Spacing scale (px):** `2`, `4`, `6`, `8`, `12`, `16`, `20`, `24`, `32`, `40`, `48`, `64`.
- **Corner radii:**
  - `--r-xs: 4px`: inline suggestion marks, `kbd` caps, cursor flags, micro action buttons.
  - `--r-sm: 6px`: standard buttons, inputs, selects, segmented controls.
  - `--r-md: 8px`: margin cards, code blocks, popovers, link cards.
  - `--r-lg: 12px`: dialogs, drawers, document list container.
  - `--r-pill: 999px`: status badges, avatars, tag chips.
- **Shadows:** Subtle warm-ink elevation in Light mode (`rgba(23,23,25,0.05..0.16)`) and crisp dark elevation with `1px` borders in Dark mode (`rgba(0,0,0,0.35..0.65)`).

---

## 6. Layout Grid & 1D Margin-Card Alignment Solver

### 6.1 Desktop Editor Shell (`1440×900`)
- **App Header:** `48px` height, `--bg-page`, `1px` bottom hairline. Left: Paraph mark + breadcrumb + title + status badge. Right: live presence avatar stack, History, Comments (count pill), primary Share button.
- **Formatting Toolbar:** `38px` height, `--bg-page`, `1px` bottom hairline. Left: undo/redo, block/inline GFM formatting. Right: `Rich | Markdown` surface switch + `Editing | Suggesting | Viewing` mode switch.
- **Review Strip:** `34px` height, `--bg-review-bar`, shown whenever `open_suggestions > 0` for `Owner`/`Edit` roles. Displays pending count, `Prev`/`Next` steppers, `Accept all`, `Reject all`, and sign-off status link.
- **Document Sheet + Marginalia Rail:**
  - Centered `.document-sheet` inside `.workspace-split` (`overflow-y: auto`).
  - `.reading-col`: `780px` wide (`700px` reading measure + `40px` left/right padding).
  - `.margin-rail`: `336px` wide, `position: relative`, separated by `1px solid var(--border-subtle)`, background `--bg-app`.
  - Every top-level margin card is positioned absolutely (`left: 16px; right: 16px`) and draws a `16px` horizontal connector tick (`::before` at `left: -17px; top: 16px`) touching the editorial rail rule.

### 6.2 1D Non-Overlapping Interval Layout Solver (`alignMarginCards`)
Margin cards must never stack blindly at the top of the rail or overlap each other. The production editor and the mock-up use the same batched read-solve-write algorithm:

1. **Trigger points:** `DOMContentLoaded`, `document.fonts.ready`, debounced `window.resize` (`requestAnimationFrame`), screen/mode switch, span/card click, and suggestion accept/reject/undo.
2. **Read phase (single layout read):**
   - Measure `railTop = rail.getBoundingClientRect().top`.
   - For each visible top-level card `i` with `data-anchor-id`:
     - Locate the first inline anchor span `el` in the reading column.
     - Compute `desiredTop[i] = Math.max(12, el.getBoundingClientRect().top - railTop - 10)`.
     - Measure `height[i] = card.offsetHeight`.
3. **Solve phase (`minGap = 10px`):**
   - **Default pass (no focused card):** Sort by `desiredTop` (preserving DOM order on ties). Set `y[0] = desiredTop[0]`; for `i > 0`, `y[i] = Math.max(desiredTop[i], y[i-1] + height[i-1] + minGap)`.
   - **Focused pass (card `k` clicked):** Pin `y[k] = desiredTop[k]`. Push cards `k+1..n-1` downward (`y[i] = Math.max(desiredTop[i], y[i-1] + height[i-1] + minGap)`). Push cards `k-1..0` upward (`y[i] = Math.min(desiredTop[i], y[i+1] - height[i] - minGap)`). If `y[0] < 12`, shift `y[0] = 12` and run one forward compaction pass so no card clips above the rail.
4. **Write phase (single style write):**
   - Apply `card.style.top = Math.round(y[i]) + 'px'`.
   - Set `rail.style.minHeight = Math.ceil(lastBottom + 32) + 'px'`.

---

## 7. Inline Marks, Nested Suggestions & Remote Cursors

### 7.1 Suggestion Spans
- **Insertion (`.sug-ins`):** `12%` to `16%` author tint (`--abg`) + `2px solid var(--afg)` bottom border.
- **Deletion (`.sug-del`):** `2px` solid strikethrough in `--afg` + muted `72%` opacity.
- **Replacement:** Adjacent `.sug-del` + `.sug-ins` sharing one `suggestionId` so accept/reject resolves atomically.
- **Formatting (`.sug-fmt`):** `2px dotted var(--afg)` bottom border; margin card states the mark delta (e.g., `Format: Bold`).
- **Deleted whole block (Version diff / multi-block):** `3px` solid author left border + `-45deg` diagonal hatch (`repeating-linear-gradient`) + strikethrough text.
- **Nested suggestion (Bob inside Alice's unaccepted insertion):**
  - Inline: Alice's emerald underline continues beneath Bob's cobalt strikethrough (`.sug-nested-del`) and cobalt insertion (`.sug-nested-ins`).
  - Rail: Bob's card renders indented inside Alice's parent card with an `L`-shaped tree connector (`↳ Inside Alice's suggestion`) and independent Accept/Reject controls.
- **Viewing mode (`.viewing-clean`):** Hides `.sug-ins`, `.sug-nested-ins`, and `.remote-cursor`; strips strikethrough and tint from `.sug-del` so readers see the clean accepted baseline.

### 7.2 Live Remote Cursors (Zero Text Occlusion)
- Caret: `2px` vertical bar (`height: 1.12em`), subtle `2.4s` opacity pulse.
- Name flag (`.cursor-flag`): `9.5px` bold UI sans, `padding: 2px 5px`, `line-height: 1`, `border-radius: 3px 3px 3px 0`.
- **Collision avoidance rule:** Default placement is above the caret (`bottom: calc(100% + 1px)`) when the caret sits on line 1 of a block or has clear vertical whitespace above it. When a caret sits on line 2+ of a wrapped paragraph where an overhead flag would touch text on the previous line, flip the flag below the line (`.cursor-flag.flag-below`, `top: calc(100% + 1px); bottom: auto; border-radius: 0 3px 3px 3px`) or anchor it at the paragraph's trailing line where bottom margin is open. Zero prose words may be covered in either theme.

---

## 8. Screen Inventory & Adaptations

1. **01 Suggesting mode:** Full editor chrome, review strip, RFC-012 prose (Rust + Loro + Postgres/SQLite), aligned margin cards via 1D solver, nested suggestion, comment thread, bidirectional hover/click focus, Accept/Reject + Undo toast, Editing/Suggesting/Viewing toggle.
2. **02 Comment focus:** Three-column split (reading pane, focused thread with open `@mention` autocomplete popover, Resolved Comments Drawer with Reopen actions and orphaned-anchor badge).
3. **03 Share dialog:** Modal centered over the real typeset RFC-012 editor + translucent blurred scrim. Invite bar, 5-role member list (`Owner`, `Edit`, `Suggest`, `Comment`, `View`), capability share links with role, expiry, `Require OIDC sign-in`, Copy link, and Revoke.
4. **04 Version history:** Author-colored diff sheet (including diagonal-hatch deleted block and inserted block) + right timeline panel with named versions, auto-save groups, `Approved by Alex` sign-off badge, `Author diffs` toggle, and `Restore` action.
5. **05 Review & sign-off:** Header `Approved (outdated, +4 edits)` badge with `Diff since approval` link, sticky reviewer action banner (`Approve` / `Request changes`), and right-hand Reviewer Picker popover with live attestation state.
6. **06 Raw Markdown mode:** CodeMirror-style source view (`JetBrains Mono`, ligatures off), line numbers, syntax highlighting, per-line collaboration gutter badges (`✎`, `💬`), right-hand line inspector rail, and `Rich | Markdown` toggle.
7. **07 Docs home:** Document index with nested folders, live search (`/`), status tabs, tag filter chips, collaborator avatar stacks, status badges, last-edited metadata, and `New doc` / `Import .md` actions.
8. **08 Mobile (`390×844`):** Phone frame with compact header, full-width `16px` prose with inline suggestions, collapsible bottom sheet with `44px` touch-target Accept/Reject buttons and card stepper (`Prev`/`Next`), and docked keyboard formatting bar (suppressing native selection-popover collisions on `pointer: coarse`).

---

## 9. Anti-Clutter Copy Rules

- Use crisp labels and factual metadata (`In review 1/2`, `3 suggestions`, `Approved (outdated, +4 edits)`).
- Never write UI copy that explains how a standard control works (no "Click Share to invite collaborators", no marketing taglines inside app chrome).
- Avoid em dashes in UI copy and documentation; use middots (`·`) for inline metadata separators, colons for key-value labels, and commas for clauses.
