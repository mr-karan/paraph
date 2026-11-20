# Paraph: orchestrator brief

You lead the build of **Paraph**, a self-hosted, real-time collaborative Markdown editor for small teams. It gives the Google Docs experience (live co-editing, a Suggesting mode with tracked changes that someone can Accept or Reject, comments anchored to text, doc-level sign-off, version history, quick sharing by link) and keeps clean Markdown as a first-class format. **Looking good is the top requirement.** The UI must feel calmer and better typeset than Google Docs, closer to Linear, iA Writer or Craft.

The repo is `~/Code/Personal/paraph`. The name means the flourish after a signature that marks a reviewed and signed-off document, and it is also the root of "paragraph". The CLI binary is `paraph`.

## Inputs in this repo

- `docs/spec-v0-go.md`: the first full product and technical spec, written for a Go backend. Its product and UX sections (1 and 2) and its risk list (section 7) still apply. Its backend sections are replaced by the decisions below.
- `docs/mockups/BRIEF.md`: the brief behind the two UI mock-ups.
- `docs/mockups/neon/index.html`: the Neon mock-up, called "Editorial Proof": Newsreader serif for prose, Plus Jakarta Sans for the UI, warm paper with a pine accent, and a dark-ink theme. All 8 screens were checked in a headless browser. Known flaws: on screen 1 the margin cards are stacked instead of aligned to their anchor lines, Alice's cursor name tag covers the text "pg_dump", and the document behind the share dialog shows as a flat grey block.
- `docs/mockups/carbon/index.html`: the Carbon mock-up. It may be a work in progress. The final version is at `/home/karan/.t3/scratch/2026-11-20-there-was-a-project-in-3fa606c3/mockups/carbon/index.html`; copy it in if it is newer.

## Decided

- **Full scope.** Nothing from the spec is cut: suggestions across multiple blocks, nested suggestions, raw Markdown editing that diffs back into the doc, sign-off, history, sharing, OIDC, audit, backup and restore.
- **Rust everywhere except the editor view.** The server is Rust (`axum`, `tokio`, WebSockets, `sqlx` with Postgres and SQLite). It ships as one static musl binary with the SPA embedded through `rust-embed`. Auth is OIDC (`openidconnect`) plus hashed share-link tokens, with the roles Owner, Edit, Suggest, Comment and View.
- **The CRDT is Loro on both sides**: the Rust crate on the server, and `loro-crdt` compiled to WASM in the browser (release 1.18.0 on 2026-11-16). The fallback is `yrs` on the server with JS Yjs and `y-prosemirror` in the browser.
- **The editor view** is Tiptap v3 / ProseMirror with `loro-prosemirror`. That binding is young (145 stars, last push 2026-08-22). Expect to fork it and own it.
- **One shared Rust crate**, compiled for both the server and WASM, holds the logic that must never diverge: the Suggest-role rules (the client uses them to build suggestions, the server uses them to validate), accept and reject including the nested cases, the Markdown projection and the raw-Markdown diff, and the stale-approval checks.
- **Verify these Loro features against the pinned docs before you rely on them**: version checkout and time travel for history, stable cursors for comment anchors, shallow snapshots to keep history from growing without bound, and per-mark expand behaviour for suggestion marks.

## Team

You are the Antigravity **Orchestrator** model. Delegate through `delegate_task` to the `antigravity` provider with these models:

| Role | Model ID |
|---|---|
| UI, design system, frontend polish | `gemini-4-neon` |
| Architecture, Rust core, CRDT and the shared crate | `gemini-4-carbon` |
| Second implementer and reviewer of every milestone | `gemini-4-hydrogen` |
| Docs, README, copy, naming | `gemini-4-argon` |
| Cheap, high-volume tasks (tests, small fixes) | `gemini-3.8-flash` |

Give each child a self-contained brief, with file paths and an explicit scope. Use `isolation: "worktree"` when children edit code in parallel. Antigravity children sometimes hit `connecting to sandbox server: connection reset by peer`. Tell them to retry the command instead of giving up.

## Order of work

0. **Spec and design pass, then stop for the user.** Ask Carbon to rewrite the backend half of the spec as `docs/spec.md` for Rust and Loro. Ask Neon to merge the best of both mock-ups into one design direction as `docs/design.md`, with a refreshed `docs/mockups/final/index.html` that fixes the known flaws. Show the user both files and the final mock-up, and wait for their approval before writing product code.
1. **Spike the riskiest pieces first:** two browsers editing one doc on Loro and `loro-prosemirror`, relayed through the Rust server. Then run the Suggest rules from the shared crate in the browser and on the server, and check that the server rejects forged updates.
2. Then follow the milestones in section 8 of `docs/spec-v0-go.md`, adapted to Rust: persistence, auth and share links, comments, suggestions including multi-block and nested ones, raw Markdown mode, history and sign-off, and backup.

Every milestone ends with its verifiable check actually run, a Hydrogen review, and a short report to the user.

## Rules

- Read `~/.agents/AGENTS.md` and `~/.agents/CODING_STANDARDS.md` and follow them.
- Nix manages this machine. Toolchains come from a `flake.nix` dev shell in this repo, never from global installs.
- Ask the user before committing, pushing, or opening a PR. No AI attribution anywhere.
- Ask before adding a dependency that is not named above.
- Keep scratch state in one `mktemp -d` directory, and clean it up. Leave no server or browser running.
- End each report with **Goal**, **Done** (files, commands, results), **Next** and **Needs you**.
