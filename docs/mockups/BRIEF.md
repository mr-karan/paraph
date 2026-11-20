# Margin: high-fidelity UI mock-up brief

Margin is a self-hosted, real-time collaborative Markdown editor for small teams. It should feel as fluent as Google Docs for live co-editing, Suggesting mode (tracked insertions and deletions that someone can Accept or Reject), comments anchored to text, sharing and version history. It should look better than Google Docs: calmer, more typographic, closer in polish to Linear, Notion, iA Writer or Craft. Treat looking good as the top requirement.

The product spec is in `spec.md` in this folder. Read sections 1 and 2 (users, UX, wireframes). Skip the backend sections.

## Deliverable

One self-contained file, `index.html`, in your assigned folder. Requirements:
- All CSS and JS inline. The only external resource allowed is Google Fonts. No images from the network: draw avatars, icons and the logo with inline SVG or CSS.
- Static mock data. No build step, no framework, no server. It must open with `file://`.
- A small screen switcher (tabs or a top strip) to move between the screens below. Each screen is a full-viewport, realistic composition with believable content: an RFC titled "RFC-012: Storage engine for event history", 3 to 4 named collaborators, real-sounding prose, a code block, a table and a task list.
- Light and dark themes with a toggle, both polished. Define colours as CSS custom properties.
- Designed at 1440x900. The mobile screen is drawn inside a phone frame at about 390x844.
- Hover and focus states on the main controls. Light motion is fine (card slide-in, cursor blink). Nothing gimmicky.

## Screens

1. **Document, Suggesting mode.** Header with doc title, a status badge (In review 1/2), live presence avatars, Share button, history and comments buttons. Formatting toolbar with an Editing / Suggesting / Viewing mode switch. A review bar ("3 suggestions · Accept all · Reject all"). The body shows inline suggestions in author colours (insertion: tinted background and underline; deletion: strikethrough; one replacement; one formatting suggestion) and two live remote cursors with name flags. The right margin holds aligned suggestion cards (Accept and Reject buttons) and a comment thread with replies and an @mention. Include one nested suggestion (Bob editing inside Alice's suggestion) with its card indented under the parent.
2. **Comment focus.** A focused comment thread with replies, a resolve button, the reply composer with an @mention popover open, and a resolved-comments drawer.
3. **Share dialog.** Members with roles (Owner, Edit, Suggest, Comment, View), an invite field, a link-sharing section with a role picker, expiry and require-login options, and a copy-link button.
4. **Version history.** A timeline of versions on the right (named versions, auto-saves, an "Approved by Alex" sign-off marker). The doc in the centre shows an author-coloured diff against the selected version, with a Restore button.
5. **Review and sign-off.** The "Request review" flow: a reviewer picker, then the reviewer's view with an "Approve / Request changes" banner, and the "Approved (outdated, +4 edits)" state with a "Diff since approval" link.
6. **Raw Markdown mode.** A CodeMirror-like source view with syntax highlighting and gutter badges for lines that carry comments or suggestions, next to the toggle back to Rich mode.
7. **Docs home.** A flat doc list with search, tags, owner avatars, status badges and last-edited times, plus an empty "New doc" call to action.
8. **Mobile.** The document on a phone: a compact header, suggestions inline, and margin cards collapsed into a bottom sheet with one card open.

## Design direction

Choose and commit to a distinctive visual direction that is your own. Name it and explain it in an HTML comment at the top of the file: typefaces (pair a reading face for the body with a UI face), palette, the 8 author colours, spacing scale and corner radii. Suggestions and comments must stay legible in both themes and pass WCAG AA contrast. The reading column should feel like a well-set page, roughly 680 to 720px wide.

Do not copy Google Docs' look or branding. Margin is its own product.

## When done

Open the file in a headless browser if one is available, check every screen in both themes, and fix layout bugs. Do not leave a server or a browser running. Report the file path, your design direction in 3 to 5 lines, and anything you could not finish.
