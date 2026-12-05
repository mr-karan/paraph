# Paraph design direction

Git history holds the earlier token tables, layout measurements and screen inventory (`git log -p -- docs/design.md`). They now live in the code: colors, type, spacing and radii are CSS custom properties for both themes in `web/src/styles/editorial.css`.

*Editorial Proof*: a technical document set like a calm galley proof, closer to Linear, iA Writer or Craft than to an office ribbon over a floating page.

- **One continuous reading sheet.** Prose sits on a warm, glare-free leaf beside a marginalia rail, separated by a single hairline rule.
- **Optical alignment over stacked sidebars.** A suggestion or comment card sits level with the text it refers to.
- **Calm hierarchy.** Color is reserved for authorship, review status and primary actions. Chrome stays quiet.
- **Controls speak for themselves.** Labels are short and factual (`In review 1/2`, `3 suggestions`). No helper sentence, tagline or subtitle explains a standard control. Use a middot between inline metadata and a colon between a key and its value, and no em dashes.
- **Legible in both themes.** Text, author colors included, keeps at least 4.5:1 contrast on its background in light and dark.
