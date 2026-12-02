import { common, createLowlight } from "lowlight";
import type { Node } from "prosemirror-model";
import { Plugin, PluginKey } from "prosemirror-state";
import { Decoration, DecorationSet } from "prosemirror-view";

const lowlight = createLowlight(common);
export const codeLanguages = [...lowlight.listLanguages(), "math", "mermaid"].sort();

type Token = { from: number; to: number; className: string };
type SyntaxTree = ReturnType<typeof lowlight.highlight>;
const tokenCache = new WeakMap<Node, Token[]>();

function tokensFor(node: Node): Token[] {
  const existing = tokenCache.get(node);
  if (existing) return existing;
  const tokens: Token[] = [];
  tokenCache.set(node, tokens);

  const language: unknown = node.attrs.language;
  if (typeof language !== "string" || !lowlight.registered(language) || node.content.size > 30_000) return tokens;
  let offset = 0;

  function visit(children: SyntaxTree["children"], className = "") {
    for (const child of children) {
      if (child.type === "text") {
        const from = offset;
        offset += child.value.length;
        if (className && from < offset) tokens.push({ from, to: offset, className });
      } else if (child.type === "element") {
        const classes = child.properties.className;
        const nextClass = Array.isArray(classes) ? classes.join(" ") : "";
        visit(child.children, [className, nextClass].filter(Boolean).join(" "));
      }
    }
  }
  visit(lowlight.highlight(language, node.textContent).children);
  return tokens;
}

function highlightDocument(doc: Node): DecorationSet {
  const highlights: Decoration[] = [];
  doc.descendants((node, pos) => {
    if (node.type.name !== "codeBlock") return;
    for (const { from, to, className } of tokensFor(node)) {
      highlights.push(Decoration.inline(pos + 1 + from, pos + 1 + to, { class: className }));
    }
    return false;
  });
  return DecorationSet.create(doc, highlights);
}

const key = new PluginKey<DecorationSet>("paraphCodeHighlight");

export function codeHighlightPlugin(): Plugin<DecorationSet> {
  return new Plugin({
    key,
    state: {
      init: (_, state) => highlightDocument(state.doc),
      apply: (tr, previous) => tr.docChanged ? highlightDocument(tr.doc) : previous,
    },
    props: {
      decorations: (state) => key.getState(state),
    },
  });
}
