---
version: 1
slug: "site-index-html"
primary_target: "site/index.html"
related_targets: []
---

# Surface: paraph.page landing (site/index.html)

Mode: Persuade. Audience: engineers who write RFCs, specs and runbooks in Markdown and already use Google Docs suggesting mode and GitHub pull requests; they have not heard of Paraph. Secondary: teams adding AI agents over MCP. Action: copy the Compose block and self-host, or read the docs. Proof: a working example document built from real Paraph behavior (suggestions, comments, an agent suggestion, an approval that goes outdated). Constraints: facts only from README, docs, PRODUCT.md; no demo link (demo is not live), no versions, badges, stats or customers; keep the mark, favicon, OG card, CNAME, robots.txt, sitemap.xml; static HTML/CSS/JS; reads fine with JS off; copy follows the STE-flavored rules and the copy deck in `.impeccable/surfaces/paraph-copy.md`.

## Direction contract

THESIS: A product page that opens on the product. The hero is one plain headline and one sentence, and a large, realistic app window follows at once. It refuses the reading-column essay, the left section index, the serif editorial look, and the retouche-style calm column that the previous build copied.

OWN-WORLD: Neutral ink on white (dark: near-black with warm off-white ink). One restrained accent: deep pine (`#1E5C50` light, `#42B39C` dark), used for the primary button and mentions. Color appears only where it means something: author colors on suggestions (cobalt for a person, teal for an agent), amber for comment anchors, green for approved, amber for outdated, the mark's red flourish. One grotesk face, Schibsted Grotesk, self-hosted; system monospace only for code and file paths. Hairline rules, 8 to 12px radii, one soft lift on the app window.

STORY: The visitor reads the headline and sentence, sees an app window with a real-looking RFC and suggestions from a person and an agent, accepts or rejects one and watches the approval go outdated, scans four short promises and five features, then copies the Compose block.

FIRST VIEWPORT: Top bar with the mark, wordmark, and four links (Agents, Self-hosting, Docs, GitHub). Left-aligned headline "Review Markdown documents together." at display scale, one sentence beneath it, and a pine "Self-host Paraph" button with a "View on GitHub" text link. The app window starts in the first viewport's lower edge on wide screens and is the main visual of the page.

FORM: seed: none (pinned). The pin, in the user's words: "Looks like a cheap clone of retouche. We shouldn't blatantly copy and make a cheap thing. We should instead get inspired by a clean copy." and "Why can't we build a nice clean modern page with content copy like the Obsidian landing page." The lead's relay added: remove the left rail, keep the interactive example, four promises, feature sections with plain-noun titles, MCP section, setup from the README Quick start, documentation links, quiet footer. Signature interaction: accept or reject a suggestion in the window, the approval badge changes to "Approved by Priya Nair, now outdated (N edits)", a diff toggle shows what changed, and a Rich/Markdown view shows the same document as source.

FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance

## Build notes

- Code-led build. No comp was generated for this round.
- Fonts: Schibsted Grotesk (self-hosted WOFF2, OFL notice in `site/assets/fonts/OFL.txt`). Literata was removed with the serif look.
- The example window is the only interactive area. Without JS it shows the same document with its three open suggestions and the approval.
- The OG card (`site/assets/og-card.png`) was regenerated to carry the new headline.
- The dark theme follows `prefers-color-scheme`; there is no toggle.
