# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

Primary: engineering teams that write RFCs, design docs, specs and runbooks in Markdown and need a review step before a document is final. They want suggesting mode, comments and explicit sign-off, and they prefer to self-host the tool next to their other infrastructure.

Secondary: teams adding AI agents (Claude, Cursor or any MCP client) to their writing workflow who want agent edits to arrive as reviewable suggestions, not silent rewrites.

## Product Purpose

Paraph is a self-hosted, real-time collaborative Markdown editor with review-grade redlines. People and AI agents co-write, suggest changes and sign off, and every document stays clean GitHub Flavored Markdown. Success is a team running its document review in Paraph instead of a mix of Google Docs comments and pull requests on Markdown files.

## Positioning

- Tracked changes (insertions, deletions, formatting, nested and cross-block suggestions) on real Markdown, validated by the server, so a reviewer with Suggest access cannot make a direct edit.
- Rich (WYSIWYG) and raw Markdown modes edit the same Loro CRDT, so comments and open suggestions survive switching modes.
- A built-in MCP server; a token scoped to Suggest makes an agent's edits arrive as attributed redlines.
- Approvals record exactly what was approved and go stale when the document changes, with a diff since sign-off.
- One Rust binary with the web app embedded, on SQLite or PostgreSQL. The same Rust core runs on the server and as WASM in the browser.

## Operating Context

Self-hosted behind a TLS reverse proxy (Docker Compose or a release binary with systemd). Sign-in through OIDC or a local administrator. Documents live in personal and team spaces with folders, tags, `[[wiki-links]]` and backlinks, and can sync two ways with a Git repository (`paraph git-sync`). Exports: Markdown, CriticMarkup, `.zip` review bundle.

## Capabilities and Constraints

- Open source under AGPL-3.0. No hosted or paid offering exists; do not imply pricing, plans or a cloud service.
- Public demo at https://demo.paraph.page: one-click guest sign-in with Edit access to a seeded workspace that resets hourly. Uploads, share links, tokens, webhooks and admin are off there. It goes live with v0.1.0; the site links to it.
- v0.1.0 is not released yet. Container images and release binaries appear only after the tag.
- The marketing site is static HTML, CSS and JS in `site/`, deployed to GitHub Pages at paraph.page. No build step.

## Brand Commitments

- Name: Paraph. A paraph is the flourish after a signature that attests a reviewed document; the word shares its root with "paragraph".
- Mark: `site/assets/paraph-mark.svg` (pilcrow stem with a signature flourish). Keep it.
- Voice: plain, specific and technical. State what the product does; no hype words, no filler taglines, no em dashes.

## Evidence on Hand

- Product facts: `README.md` and `docs/` (self-hosting, authentication, MCP and agents, git sync, architecture).
- Real product screenshots: not yet captured; they will come from the demo seed workspace. Until then, any product depiction must be built from real UI behavior, not invented features.
- No customers, testimonials, logos, benchmarks, download counts or press exist. Do not fabricate any.

## Product Principles

1. Review is the product: every surface should make proposing, discussing and approving a change clearer.
2. Markdown stays the source of truth; nothing locks content into a proprietary format.
3. Humans decide. Agents propose through the same review path as people.
4. Simple to run: one binary, one database, self-hosted.

## Accessibility & Inclusion

Target WCAG 2.2 AA: keyboard access, visible focus, sufficient contrast in light and dark themes, and reduced-motion support.
