import { Extension } from "@tiptap/core";
import { Plugin, PluginKey, type EditorState } from "prosemirror-state";
import { Decoration, DecorationSet, type EditorView } from "prosemirror-view";
import { listDocs, type DocRecord } from "../api/client";

const key = new PluginKey("paraphWikiLinks");
type Candidate = Pick<DocRecord, "slug" | "title">;
export interface WikiMenu {
  items: Candidate[];
  index: number;
  left: number;
  top: number;
  choose: (item: Candidate) => void;
}

function trigger(state: EditorState) {
  const { empty, $from } = state.selection;
  if (!empty || !$from.parent.inlineContent || $from.parent.type.spec.code ||
    $from.marks().some(mark => mark.type.name === "code" || mark.type.name === "link")) return null;
  const before = $from.parent.textBetween(0, $from.parentOffset, "\n", "\n");
  const match = /\[\[([^\[\]\n]{0,128})$/.exec(before);
  return match ? { from: $from.pos - match[0].length, query: match[1] ?? "" } : null;
}

interface Options {
  enabled: () => boolean;
  canList: () => boolean;
  navigate: (slug: string) => void;
  insert: (view: EditorView, from: number, to: number, text: string) => void;
  show: (menu: WikiMenu | null) => void;
  error: (error: unknown) => void;
}

export const WikiLinks = Extension.create<Options>({
  name: "wikiLinks",
  priority: 1200,
  addProseMirrorPlugins() {
    const options = this.options;
    const catalog: Candidate[] = [];
    const known = new Set<string>();
    let loaded = false;
    let requested = false;
    let index = 0;
    let dismissed = "";
    let previous = "";
    let menu: WikiMenu | null = null;

    async function load(view: EditorView) {
      requested = true;
      try {
        let offset = 0;
        for (;;) {
          const page = await listDocs({ limit: 100, offset });
          if (view.isDestroyed) return;
          catalog.push(...page.items.map(({ slug, title }) => ({ slug, title })));
          for (const item of page.items) known.add(item.slug);
          offset += page.items.length;
          if (!page.items.length || offset >= page.total) break;
        }
        loaded = true;
        if (!view.isDestroyed) view.dispatch(view.state.tr.setMeta(key, true));
      } catch (error) { if (!view.isDestroyed) options.error(error); }
    }
    function display(view: EditorView, next: WikiMenu | null) {
      menu = next;
      const selected = menu?.items[menu.index];
      if (selected) {
        view.dom.setAttribute("aria-controls", "wiki-options");
        view.dom.setAttribute("aria-activedescendant", "wiki-option-" + selected.slug);
      } else if (view.dom.getAttribute("aria-controls") === "wiki-options") {
        view.dom.removeAttribute("aria-controls");
        view.dom.removeAttribute("aria-activedescendant");
      }
      options.show(menu);
    }
    function update(view: EditorView) {
      const active = options.enabled() && view.editable && view.hasFocus() ? trigger(view.state) : null;
      const signature = active ? active.from + ":" + active.query : "";
      if (signature !== previous) { index = 0; dismissed = ""; previous = signature; }
      menu = null;
      if (options.canList() && !requested && (active || view.dom.querySelector(".wiki-link"))) void load(view);
      if (active && signature !== dismissed) {
        const needle = active.query.toLowerCase();
        const items = catalog.filter(i => (i.slug.toLowerCase().includes(needle) || i.title.toLowerCase().includes(needle))).slice(0, 6);
        if (items.length) {
          const caret = view.coordsAtPos(view.state.selection.from);
          const height = items.length * 42 + 12;
          menu = { items, index, left: Math.max(8, Math.min(caret.left, innerWidth - 288)),
            top: caret.bottom + height < innerHeight ? caret.bottom + 4 : Math.max(8, caret.top - height),
            choose(item) {
              const current = trigger(view.state);
              if (!view.editable || !current || current.from !== active.from || current.query !== active.query) return;
              // Keep an already typed prefix, including its suggestion marks.
              const append = item.slug.startsWith(current.query);
              const end = view.state.selection.from;
              options.insert(view, append ? end : current.from + 2, end,
                (append ? item.slug.slice(current.query.length) : item.slug) + "]]");
              view.focus();
            } };
        }
      }
      display(view, menu);
    }
    return [new Plugin({
      key,
      state: {
        init: () => DecorationSet.empty,
        apply(tr, old: DecorationSet) {
          if (!tr.docChanged && !tr.getMeta(key)) return old;
          const marks: Decoration[] = [];
          tr.doc.descendants((node, pos) => {
            if (!node.isTextblock) return;
            if (node.type.spec.code) return false;
            // Preserve ProseMirror offsets across formatting and suggestion marks.
            // Ineligible content interrupts a link without shifting later offsets.
            let text = "";
            node.forEach(child => {
              text += child.text && !child.marks.some(m => ["link", "code"].includes(m.type.name))
                ? child.text : "\0".repeat(child.nodeSize);
            });
            for (const match of text.matchAll(/\[\[([a-zA-Z0-9_-]{1,128})\]\]/g)) {
              const slug = match[1]!;
              const broken = loaded && !known.has(slug);
              marks.push(Decoration.inline(pos + 1 + match.index, pos + 1 + match.index + match[0].length, {
                nodeName: "a", href: "/d/" + slug, class: "wiki-link" + (broken ? " broken" : ""),
                title: broken ? "Document unavailable" : slug,
              }));
            }
            return false;
          });
          return DecorationSet.create(tr.doc, marks);
        },
      },
      props: {
        decorations: state => options.enabled() ? key.getState(state) : null,
        handleClick(_view, _pos, event) {
          const link = event.target instanceof Element && event.target.closest("a.wiki-link");
          if (!link || event.ctrlKey || event.metaKey || event.shiftKey) return false;
          options.navigate(link.getAttribute("href")!.slice(3));
          return true;
        },
        handleKeyDown(view, event) {
          if (!menu || event.isComposing) return false;
          if (event.key === "Enter" || event.key === "Tab") {
            const item = menu.items[index];
            if (item) menu.choose(item);
          } else if (event.key === "Escape") dismissed = previous;
          else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            index = (index + (event.key === "ArrowDown" ? 1 : -1) + menu.items.length) % menu.items.length;
          } else return false;
          update(view);
          return true;
        },
        handleDOMEvents: { blur(view) { display(view, null); return false; } },
      },
      view(view) {
        const position = () => update(view);
        window.addEventListener("scroll", position, true);
        window.addEventListener("resize", position);
        return { update, destroy() {
          window.removeEventListener("scroll", position, true);
          window.removeEventListener("resize", position);
          options.show(null);
        } };
      },
    })];
  },
});
