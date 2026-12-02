import { Extension, type ChainedCommands, type Editor } from "@tiptap/core";
import { Plugin, PluginKey, type EditorState } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";

export type SlashCommandId =
  | "heading-1" | "heading-2" | "heading-3"
  | "bullet-list" | "ordered-list" | "task-list"
  | "blockquote" | "code-block" | "mermaid" | "math" | "table" | "divider";

export interface SlashCommand {
  id: SlashCommandId;
  label: string;
  keywords: readonly string[];
  apply: (chain: ChainedCommands) => ChainedCommands;
}

/** An open menu: `from` is the `/`, `to` is the end of the typed query. */
export interface SlashMenu {
  from: number;
  to: number;
  query: string;
  items: readonly SlashCommand[];
  index: number;
}

type SlashMeta = { open: number } | { index: number } | "close";

function codeBlock(language: string | null, text: string) {
  return (chain: ChainedCommands) => chain.insertContent({
    type: "codeBlock",
    attrs: { language },
    content: text ? [{ type: "text", text }] : [],
  });
}

const slashCommands: readonly SlashCommand[] = [
  { id: "heading-1", label: "Heading 1", keywords: ["h1", "title"], apply: (c) => c.setNode("heading", { level: 1 }) },
  { id: "heading-2", label: "Heading 2", keywords: ["h2", "subtitle"], apply: (c) => c.setNode("heading", { level: 2 }) },
  { id: "heading-3", label: "Heading 3", keywords: ["h3"], apply: (c) => c.setNode("heading", { level: 3 }) },
  { id: "bullet-list", label: "Bullet list", keywords: ["ul", "unordered"], apply: (c) => c.toggleBulletList() },
  { id: "ordered-list", label: "Numbered list", keywords: ["ol", "ordered"], apply: (c) => c.toggleOrderedList() },
  { id: "task-list", label: "Task list", keywords: ["todo", "checkbox", "checklist"], apply: (c) => c.toggleTaskList() },
  { id: "blockquote", label: "Quote", keywords: ["blockquote", "citation"], apply: (c) => c.setBlockquote() },
  { id: "code-block", label: "Code block", keywords: ["pre", "snippet"], apply: codeBlock(null, "") },
  {
    id: "mermaid", label: "Mermaid diagram", keywords: ["diagram", "flowchart", "chart"],
    apply: codeBlock("mermaid", "flowchart LR\n  A[Start] --> B[End]"),
  },
  { id: "math", label: "Math equation", keywords: ["equation", "latex", "katex", "formula"], apply: codeBlock("math", "E = mc^2") },
  { id: "table", label: "Table", keywords: ["grid"], apply: (c) => c.insertTable({ rows: 3, cols: 3, withHeaderRow: true }) },
  { id: "divider", label: "Divider", keywords: ["hr", "rule", "separator", "line"], apply: (c) => c.setHorizontalRule() },
];

function isSubsequence(query: string, text: string): boolean {
  let at = 0;
  for (const char of text) if (char === query[at]) at += 1;
  return at === query.length;
}

function rank(command: SlashCommand, query: string): number | null {
  const label = command.label.toLowerCase();
  if (label.startsWith(query)) return 0;
  const words = [...label.split(" "), command.id, ...command.keywords];
  if (words.some((word) => word.startsWith(query))) return 1;
  return query.length > 1 && isSubsequence(query, label) ? 2 : null;
}

function filterSlashCommands(query: string): readonly SlashCommand[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return slashCommands;
  return slashCommands
    .map((command) => ({ command, score: rank(command, needle) }))
    .filter((entry): entry is { command: SlashCommand; score: number } => entry.score !== null)
    .sort((a, b) => a.score - b.score)
    .map(({ command }) => command);
}

const slashKey = new PluginKey<SlashMenu | null>("paraphSlashCommands");

// `/` opens the menu in a plain paragraph at its empty start or after whitespace,
// never mid-word (`a/b`, `https://`), in inline code, or in table cells.
function isAllowedContext(state: EditorState, from: number, to: number): boolean {
  const $from = state.doc.resolve(from);
  if ($from.parent.type.name !== "paragraph") return false;
  for (let depth = $from.depth - 1; depth > 0; depth -= 1) {
    if ($from.node(depth).type.spec.tableRole) return false;
  }
  const activeMarks = state.storedMarks ?? $from.marks();
  const headMarks = state.storedMarks ?? state.selection.$head.marks();
  if ([...activeMarks, ...headMarks].some((mark) => mark.type.name === "code")) return false;
  const codeMark = state.schema.marks.code;
  if (codeMark && to > from && state.doc.rangeHasMark(from, to, codeMark)) return false;
  return true;
}

function canOpenAt(state: EditorState, from: number, to: number): boolean {
  if (from !== to || !isAllowedContext(state, from, to)) return false;
  const $from = state.doc.resolve(from);
  const before = $from.nodeBefore;
  if (!before) return $from.parent.content.size === 0;
  return before.isText ? /\s$/.test(before.text ?? "") : before.type.name === "hardBreak";
}

function derive(state: EditorState, from: number, to: number, previous: SlashMenu | null): SlashMenu | null {
  const { doc, selection } = state;
  if (!selection.empty || from < 0 || to > doc.content.size || to <= from) return null;
  const $from = doc.resolve(from);
  if (!$from.sameParent(doc.resolve(to)) || !$from.sameParent(selection.$head)) return null;
  if (!isAllowedContext(state, from, to)) return null;
  if (selection.head <= from || selection.head > to) return null;
  if (doc.textBetween(from, from + 1) !== "/") return null;
  const query = doc.textBetween(from + 1, to, "\n", "\n");
  if (/^\s|\n/.test(query)) return null;
  const items = filterSlashCommands(query);
  if (items.length === 0 && /\s$/.test(query)) return null;
  const index = previous?.query === query ? Math.min(previous.index, Math.max(items.length - 1, 0)) : 0;
  return { from, to, query, items, index };
}

function setMeta(view: EditorView, meta: SlashMeta) {
  view.dispatch(view.state.tr.setMeta(slashKey, meta));
}

export function closeSlashMenu(view: EditorView) {
  if (slashKey.getState(view.state)) setMeta(view, "close");
}

export function highlightSlashCommand(view: EditorView, index: number) {
  const menu = slashKey.getState(view.state);
  if (menu && index !== menu.index && index >= 0 && index < menu.items.length) setMeta(view, { index });
}

export function runSlashCommand(editor: Editor, command: SlashCommand): boolean {
  const menu = slashKey.getState(editor.state);
  if (!menu || !editor.isEditable || !isAllowedContext(editor.state, menu.from, menu.to)) {
    closeSlashMenu(editor.view);
    return false;
  }
  const range = { from: menu.from, to: menu.to };
  if (!command.apply(editor.can().chain().deleteRange(range)).run()) {
    closeSlashMenu(editor.view);
    return false;
  }
  return command.apply(editor.chain().focus().deleteRange(range)).run();
}

interface SlashCommandOptions {
  /** Extra gate beyond `editor.isEditable`, such as the editing mode. */
  isEnabled: () => boolean;
  onChange: (menu: SlashMenu | null) => void;
}

export const SlashCommands = Extension.create<SlashCommandOptions>({
  name: "slashCommands",
  // Run before list, table, and code block keymaps so Enter, Tab, and arrows reach the open menu.
  priority: 1100,
  addOptions() {
    return { isEnabled: () => false, onChange: () => {} };
  },
  addProseMirrorPlugins() {
    const { editor, options } = this;
    const enabled = () => editor.isEditable && options.isEnabled();

    return [new Plugin<SlashMenu | null>({
      key: slashKey,
      state: {
        init: () => null,
        apply(tr, menu, _old, state) {
          const meta = tr.getMeta(slashKey) as SlashMeta | undefined;
          if (meta === "close") return null;
          if (meta && "open" in meta) return derive(state, meta.open, meta.open + 1, null);
          if (!menu) return null;
          if (meta) return { ...menu, index: meta.index };
          if (!tr.docChanged && !tr.selectionSet && !tr.storedMarksSet) return menu;
          return derive(state, tr.mapping.map(menu.from, 1), tr.mapping.map(menu.to, 1), menu);
        },
      },
      view() {
        let shown: SlashMenu | null = null;
        return {
          update(view) {
            const menu = enabled() ? slashKey.getState(view.state) ?? null : null;
            if (menu !== shown) options.onChange(shown = menu);
          },
          destroy() {
            if (shown) options.onChange(null);
          },
        };
      },
      props: {
        handleTextInput(view, from, to, text) {
          if (text !== "/" || view.composing || !enabled() || !canOpenAt(view.state, from, to)) return false;
          view.dispatch(view.state.tr.insertText("/", from, to).setMeta(slashKey, { open: from }));
          return true;
        },
        handleKeyDown(view, event) {
          const menu = slashKey.getState(view.state);
          if (!menu || !enabled() || event.isComposing || event.altKey || event.ctrlKey || event.metaKey) return false;
          const count = menu.items.length;
          switch (event.key) {
            case "ArrowDown":
            case "ArrowUp":
              if (!count) return false;
              setMeta(view, { index: (menu.index + (event.key === "ArrowDown" ? 1 : count - 1)) % count });
              return true;
            case "Enter":
            case "Tab": {
              const command = menu.items[menu.index];
              if (!command) {
                setMeta(view, "close");
                return false;
              }
              runSlashCommand(editor, command);
              return true;
            }
            case "Escape":
              setMeta(view, "close");
              return true;
            default:
              return false;
          }
        },
        handleDOMEvents: {
          blur(view) {
            closeSlashMenu(view);
            return false;
          },
        },
        attributes(state): Record<string, string> {
          const menu = slashKey.getState(state);
          if (!menu || !enabled()) return {};
          const active = menu.items[menu.index];
          return {
            "aria-controls": "slash-command-menu",
            "aria-expanded": "true",
            "aria-autocomplete": "list",
            ...(active ? { "aria-activedescendant": `slash-command-option-${active.id}` } : {}),
          };
        },
      },
    })];
  },
});
