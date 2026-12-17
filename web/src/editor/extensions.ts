import { ParaphImage, type ImageUploadOptions } from "./image-upload";
import { codeHighlightPlugin, codeLanguages } from "./code-highlight";
import { MathRenderError, renderMath } from "./math";
import { renderMermaid } from "./mermaid";
import { Extension, Mark as TiptapMark, Node as TiptapNode, mergeAttributes } from "@tiptap/core";
import Blockquote from "@tiptap/extension-blockquote";
import Bold from "@tiptap/extension-bold";
import BulletList from "@tiptap/extension-bullet-list";
import Code from "@tiptap/extension-code";
import CodeBlock from "@tiptap/extension-code-block";
import Document from "@tiptap/extension-document";
import HardBreak from "@tiptap/extension-hard-break";
import Heading from "@tiptap/extension-heading";
import HorizontalRule from "@tiptap/extension-horizontal-rule";
import Italic from "@tiptap/extension-italic";
import Link from "@tiptap/extension-link";
import ListItem from "@tiptap/extension-list-item";
import OrderedList from "@tiptap/extension-ordered-list";
import Paragraph from "@tiptap/extension-paragraph";
import Strike from "@tiptap/extension-strike";
import { Table } from "@tiptap/extension-table";
import TableCell from "@tiptap/extension-table-cell";
import TableHeader from "@tiptap/extension-table-header";
import TableRow from "@tiptap/extension-table-row";
import TaskItem from "@tiptap/extension-task-item";
import TaskList from "@tiptap/extension-task-list";
import Text from "@tiptap/extension-text";
import { LoroList, LoroMap, LoroText } from "loro-prosemirror/wasm";
import {
  CHILDREN_KEY,
  type CursorEphemeralStore,
  type CursorPluginOptions,
  type LoroDocType,
  LoroEphemeralCursorPlugin,
  LoroSyncPlugin,
  CommentHighlightPlugin,
  loroSyncPluginKey,
  LoroUndoPlugin,
  redo,
  resolvePmRangeToLoroText,
  safeSetSelection,
  undo,
} from "loro-prosemirror";
import { Fragment, Slice } from "prosemirror-model";
import { keymap } from "prosemirror-keymap";
import { Plugin, PluginKey, TextSelection } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import type {
  WasmSuggestFormatMarkType,
  WasmSuggestFormatOp,
} from "../wasm/bridge";

import {
  renderSuggestionBlock, suggestJoin, suggestRangeEdit, suggestSplit,
  type SuggestModeController,
} from "./editor-suggestions";

import { h, render } from "vue";
import AuthorName from "../components/AuthorName.vue";
import { authorSlotFromId, isAgentActor, slotClass } from "../utils/presentation";

const suggestingModePluginKey = new PluginKey("paraphSuggestingMode");

export function runSuggestTextEdit(
  view: EditorView,
  controller: SuggestModeController,
  from: number,
  to: number,
  insertText: string,
  direction: "backward" | "forward",
): boolean {
  const loroState = loroSyncPluginKey.getState(view.state);
  if (!loroState) {
    return true;
  }
  const resolved = resolvePmRangeToLoroText(
    loroState.doc,
    loroState.mapping,
    view.state.doc,
    from,
    to,
  );
  if (!resolved) {
    if (from === to) return true;
    const content = insertText ? Fragment.from(view.state.schema.text(insertText)) : Fragment.empty;
    return suggestRangeEdit(view, controller, from, to, new Slice(content, 0, 0));
  }

  const container = loroState.doc.getContainerById(resolved.containerId);
  const lenBefore = container instanceof LoroText ? container.length : 0;

  const result = controller.applyTextEdit(
    resolved.containerId,
    resolved.startUtf16,
    resolved.endUtf16,
    insertText,
  );
  if (!result) {
    return true;
  }

  const afterContainer = loroState.doc.getContainerById(resolved.containerId);
  let lenAfter = lenBefore;
  if (afterContainer instanceof LoroText) {
    lenAfter = afterContainer.length;
  } else if (afterContainer instanceof LoroMap) {
    const ch = afterContainer.get(CHILDREN_KEY);
    if (ch instanceof LoroList && ch.length > 0) {
      const first = ch.get(0);
      if (first instanceof LoroText) {
        lenAfter = first.length;
      }
    }
  }

  let nextUtf16: number;
  if (insertText.length > 0 || direction === "forward") {
    nextUtf16 = resolved.endUtf16 + (lenAfter - lenBefore);
  } else {
    nextUtf16 = resolved.startUtf16;
  }

  safeSetSelection(view, resolved.textStartPmPos + Math.max(0, nextUtf16));
  return true;
}

export function applySuggestFormatOnSelection(
  view: EditorView,
  controller: SuggestModeController,
  markType: WasmSuggestFormatMarkType,
  markAttrs: Record<string, unknown> | null = null,
): boolean {
  const { from, to, empty } = view.state.selection;
  if (empty) {
    return false;
  }
  const $from = view.state.doc.resolve(from);
  if ($from.parent.type.name === "codeBlock") {
    return false;
  }
  const loroState = loroSyncPluginKey.getState(view.state);
  if (!loroState) {
    return false;
  }
  const resolved = resolvePmRangeToLoroText(
    loroState.doc,
    loroState.mapping,
    view.state.doc,
    from,
    to,
  );
  if (!resolved) {
    return false;
  }

  const schemaMark = view.state.schema.marks[markType];
  const hasExistingMark = schemaMark
    ? view.state.doc.rangeHasMark(from, to, schemaMark)
    : false;
  // Replacing a link proposes the new destination, even over a linked range.
  const op: WasmSuggestFormatOp = markType === "link"
    ? (markAttrs ? "add" : "remove")
    : (hasExistingMark ? "remove" : "add");

  const result = controller.applyFormatEdit(
    resolved.containerId,
    resolved.startUtf16,
    resolved.endUtf16,
    markType,
    op,
    markAttrs,
  );
  if (!result) {
    return false;
  }

  safeSetSelection(
    view,
    resolved.textStartPmPos + resolved.startUtf16,
    resolved.textStartPmPos + resolved.endUtf16,
  );
  return true;
}

function backwardUtf16Step(view: EditorView, pos: number): number {
  const $pos = view.state.doc.resolve(pos);
  if ($pos.parentOffset <= 0) {
    return 0;
  }
  const beforeText = $pos.parent.textBetween(
    Math.max(0, $pos.parentOffset - 2),
    $pos.parentOffset,
  );
  if (beforeText.length === 0) {
    return 0;
  }
  const lastCode = beforeText.charCodeAt(beforeText.length - 1);
  if (beforeText.length >= 2 && lastCode >= 0xdc00 && lastCode <= 0xdfff) {
    return 2;
  }
  return 1;
}

function forwardUtf16Step(view: EditorView, pos: number): number {
  const $pos = view.state.doc.resolve(pos);
  const maxOffset = $pos.parent.content.size;
  if ($pos.parentOffset >= maxOffset) {
    return 0;
  }
  const afterText = $pos.parent.textBetween(
    $pos.parentOffset,
    Math.min(maxOffset, $pos.parentOffset + 2),
  );
  if (afterText.length === 0) {
    return 0;
  }
  const firstCode = afterText.charCodeAt(0);
  if (afterText.length >= 2 && firstCode >= 0xd800 && firstCode <= 0xdbff) {
    return 2;
  }
  return 1;
}

export function SuggestingModePlugin(
  controller: SuggestModeController,
): Plugin {
  let compositionSelection: { from: number; to: number } | null = null;
  let compositionPendingEnd = false;
  let compositionHandledByTextInput = false;

  return new Plugin({
    key: suggestingModePluginKey,
    filterTransaction(tr) {
      if (controller.getMode() !== "suggesting") {
        return true;
      }
      if (!tr.docChanged) {
        return true;
      }
      const syncMeta = tr.getMeta(loroSyncPluginKey) as
        | { type?: string }
        | undefined;
      return (
        syncMeta?.type === "non-local-updates" ||
        syncMeta?.type === "update-state"
      );
    },
    props: {
      handleDOMEvents: {
        compositionstart(view) {
          if (controller.getMode() === "suggesting") {
            const { from, to } = view.state.selection;
            compositionSelection = { from, to };
            compositionPendingEnd = false;
            compositionHandledByTextInput = false;
          }
          return false;
        },
        compositionend(view, event) {
          if (controller.getMode() !== "suggesting") {
            compositionSelection = null;
            compositionPendingEnd = false;
            compositionHandledByTextInput = false;
            return false;
          }
          const committed = (event as CompositionEvent).data ?? "";
          const sel = compositionSelection ?? {
            from: view.state.selection.from,
            to: view.state.selection.to,
          };
          compositionSelection = null;
          if (committed.length === 0) {
            compositionPendingEnd = false;
            compositionHandledByTextInput = false;
            return false;
          }
          compositionPendingEnd = true;
          compositionHandledByTextInput = false;
          setTimeout(() => {
            compositionPendingEnd = false;
            if (compositionHandledByTextInput) {
              compositionHandledByTextInput = false;
              return;
            }
            if (view.isDestroyed || controller.getMode() !== "suggesting") {
              return;
            }
            runSuggestTextEdit(
              view,
              controller,
              sel.from,
              sel.to,
              committed,
              "forward",
            );
          }, 0);
          return false;
        },
        cut(view, event) {
          if (controller.getMode() !== "suggesting") {
            return false;
          }
          event.preventDefault();
          const { from, to, empty } = view.state.selection;
          if (empty) {
            return true;
          }
          const selectedText = view.state.doc.textBetween(from, to, "\n");
          const clipEvent = event as ClipboardEvent;
          if (selectedText.length > 0) {
            clipEvent.clipboardData?.setData("text/plain", selectedText);
          }
          return runSuggestTextEdit(view, controller, from, to, "", "backward");
        },
        beforeinput(view, event) {
          if (controller.getMode() !== "suggesting") {
            return false;
          }
          if (view.composing) {
            return false;
          }
          const inputEvent = event as InputEvent;
          if (
            inputEvent.inputType === "historyUndo" ||
            inputEvent.inputType === "historyRedo"
          ) {
            inputEvent.preventDefault();
            return true;
          }
          if (inputEvent.inputType === "insertParagraph") {
            inputEvent.preventDefault();
            return suggestSplit(view, controller);
          }
          if (inputEvent.inputType === "deleteByCut") {
            inputEvent.preventDefault();
            const { from, to, empty } = view.state.selection;
            if (empty) {
              return true;
            }
            const selectedText = view.state.doc.textBetween(from, to, "\n");
            if (
              selectedText.length > 0 &&
              typeof navigator !== "undefined" &&
              navigator.clipboard?.writeText
            ) {
              void navigator.clipboard.writeText(selectedText).catch(() => {
                // Clipboard API may be unavailable in restricted contexts.
              });
            }
            return runSuggestTextEdit(
              view,
              controller,
              from,
              to,
              "",
              "backward",
            );
          }
          if (
            inputEvent.inputType === "insertText" &&
            typeof inputEvent.data === "string" &&
            inputEvent.data.length > 0
          ) {
            inputEvent.preventDefault();
            const { from, to } = view.state.selection;
            return runSuggestTextEdit(
              view,
              controller,
              from,
              to,
              inputEvent.data,
              "forward",
            );
          }
          if (inputEvent.inputType === "deleteContentBackward") {
            inputEvent.preventDefault();
            const { from, to, empty } = view.state.selection;
            if (!empty) {
              return runSuggestTextEdit(view, controller, from, to, "", "backward");
            }
            const step = backwardUtf16Step(view, from);
            if (step === 0) return suggestJoin(view, controller, true);
            return runSuggestTextEdit(
              view,
              controller,
              from - step,
              from,
              "",
              "backward",
            );
          }
          if (inputEvent.inputType === "deleteContentForward") {
            inputEvent.preventDefault();
            const { from, to, empty } = view.state.selection;
            if (!empty) {
              return runSuggestTextEdit(view, controller, from, to, "", "forward");
            }
            const step = forwardUtf16Step(view, from);
            if (step === 0) return suggestJoin(view, controller, false);
            return runSuggestTextEdit(
              view,
              controller,
              from,
              from + step,
              "",
              "forward",
            );
          }
          return false;
        },
      },
      handleTextInput(view, from, to, text) {
        if (controller.getMode() !== "suggesting") {
          return false;
        }
        if (view.composing) {
          return true;
        }
        if (compositionSelection !== null || compositionPendingEnd) {
          compositionHandledByTextInput = true;
        }
        return runSuggestTextEdit(view, controller, from, to, text, "forward");
      },
      handleKeyDown(view, event) {
        if (controller.getMode() !== "suggesting") {
          return false;
        }

        const mod = event.ctrlKey || event.metaKey;
        if (mod && !event.altKey) {
          const lower = event.key.toLowerCase();
          if (lower === "z" || lower === "y") {
            event.preventDefault();
            return true;
          }
          if (lower === "b" && !event.shiftKey) {
            event.preventDefault();
            return applySuggestFormatOnSelection(view, controller, "bold");
          }
          if (lower === "i" && !event.shiftKey) {
            event.preventDefault();
            return applySuggestFormatOnSelection(view, controller, "italic");
          }
          if (lower === "e" && !event.shiftKey) {
            event.preventDefault();
            return applySuggestFormatOnSelection(view, controller, "code");
          }
          if ((lower === "s" || lower === "x") && event.shiftKey) {
            event.preventDefault();
            return applySuggestFormatOnSelection(view, controller, "strike");
          }
          return false;
        }

        if (event.altKey) {
          return false;
        }

        if (event.key === "Backspace") {
          event.preventDefault();
          const { from, to, empty } = view.state.selection;
          if (!empty) {
            return runSuggestTextEdit(view, controller, from, to, "", "backward");
          }
          const step = backwardUtf16Step(view, from);
          if (step === 0) return suggestJoin(view, controller, true);
          return runSuggestTextEdit(
            view,
            controller,
            from - step,
            from,
            "",
            "backward",
          );
        }

        if (event.key === "Delete") {
          event.preventDefault();
          const { from, to, empty } = view.state.selection;
          if (!empty) {
            return runSuggestTextEdit(view, controller, from, to, "", "forward");
          }
          const step = forwardUtf16Step(view, from);
          if (step === 0) return suggestJoin(view, controller, false);
          return runSuggestTextEdit(
            view,
            controller,
            from,
            from + step,
            "",
            "forward",
          );
        }

        if (event.key === "Enter") {
          event.preventDefault();
          return suggestSplit(view, controller);
        }

        return false;
      },
      handlePaste(view, event, slice) {
        if (controller.getMode() !== "suggesting") {
          return false;
        }
        event.preventDefault();
        const plain = event.clipboardData?.getData("text/plain") ?? "";
        const { from, to } = view.state.selection;
        if (slice.content.childCount > 1 || /[\r\n]/.test(plain)) {
          return suggestRangeEdit(view, controller, from, to, slice);
        }
        if (!plain) return true;
        return runSuggestTextEdit(view, controller, from, to, plain, "forward");
      },
      handleDrop(_view, event) {
        if (controller.getMode() !== "suggesting") {
          return false;
        }
        event.preventDefault();
        return true;
      },
    },
  });
}

function commonSuggestionMarkAttributes(idDataAttr: string) {
  return {
    id: {
      default: null,
      parseHTML: (el: HTMLElement) => el.getAttribute(idDataAttr),
      renderHTML: (attrs: Record<string, unknown>) =>
        attrs["id"] != null ? { [idDataAttr]: String(attrs["id"]) } : {},
    },
    authorId: {
      default: null,
      parseHTML: (el: HTMLElement) => el.getAttribute("data-author-id"),
      renderHTML: (attrs: Record<string, unknown>) =>
        attrs["authorId"] != null
          ? { "data-author-id": String(attrs["authorId"]) }
          : {},
    },
    authorName: {
      default: null,
      parseHTML: (el: HTMLElement) => el.getAttribute("data-author-name"),
      renderHTML: (attrs: Record<string, unknown>) =>
        attrs["authorName"] != null
          ? { "data-author-name": String(attrs["authorName"]) }
          : {},
    },
    createdAt: {
      default: null,
      parseHTML: (el: HTMLElement) => {
        const raw = el.getAttribute("data-created-at");
        if (raw === null) {
          return null;
        }
        const parsed = Number(raw);
        return Number.isFinite(parsed) ? parsed : null;
      },
      renderHTML: (attrs: Record<string, unknown>) =>
        attrs["createdAt"] != null
          ? { "data-created-at": String(attrs["createdAt"]) }
          : {},
    },
    parentId: {
      default: null,
      parseHTML: (el: HTMLElement) => el.getAttribute("data-parent-id"),
      renderHTML: (attrs: Record<string, unknown>) =>
        attrs["parentId"] != null
          ? { "data-parent-id": String(attrs["parentId"]) }
          : {},
    },
  };
}

export interface SuggestionColorOptions {
  resolveAuthorSlot: (authorId: string) => string;
}

export const SuggestionInsertMark = TiptapMark.create<SuggestionColorOptions>({
  name: "suggestionInsert",
  inclusive: false,
  excludes: "",
  addOptions() {
    return { resolveAuthorSlot: authorSlotFromId };
  },
  addAttributes() {
    return commonSuggestionMarkAttributes("data-suggestion-insert");
  },
  parseHTML() {
    return [{ tag: "span[data-suggestion-insert]" }];
  },
  renderHTML({ HTMLAttributes }) {
    const authorId =
      typeof HTMLAttributes["data-author-id"] === "string"
        ? HTMLAttributes["data-author-id"]
        : "";
    const slot = this.options.resolveAuthorSlot(authorId);
    return [
      "span",
      mergeAttributes(HTMLAttributes, {
        "data-suggestion-id": HTMLAttributes["data-suggestion-insert"],
        class: `sug-span sug-ins ${slot}`,
      }),
      0,
    ];
  },
});

export const SuggestionDeleteMark = TiptapMark.create<SuggestionColorOptions>({
  name: "suggestionDelete",
  inclusive: false,
  excludes: "",
  addOptions() {
    return { resolveAuthorSlot: authorSlotFromId };
  },
  addAttributes() {
    return {
      ...commonSuggestionMarkAttributes("data-suggestion-delete"),
      deletionSource: {
        default: null,
        parseHTML: (el: HTMLElement) => el.getAttribute("data-deletion-source"),
        renderHTML: (attrs: Record<string, unknown>) =>
          typeof attrs["deletionSource"] === "string"
            ? { "data-deletion-source": attrs["deletionSource"] }
            : {},
      },
    };
  },
  parseHTML() {
    return [{ tag: "span[data-suggestion-delete]" }];
  },
  renderHTML({ HTMLAttributes }) {
    const authorId =
      typeof HTMLAttributes["data-author-id"] === "string"
        ? HTMLAttributes["data-author-id"]
        : "";
    const slot = this.options.resolveAuthorSlot(authorId);
    return [
      "span",
      mergeAttributes(HTMLAttributes, {
        "data-suggestion-id": HTMLAttributes["data-suggestion-delete"],
        class: `sug-span sug-del ${slot}`,
      }),
      0,
    ];
  },
});

export const SuggestionFormatMark = TiptapMark.create<SuggestionColorOptions>({
  name: "suggestionFormat",
  inclusive: false,
  excludes: "",
  addOptions() {
    return { resolveAuthorSlot: authorSlotFromId };
  },
  addAttributes() {
    return {
      ...commonSuggestionMarkAttributes("data-suggestion-format"),
      op: {
        default: "add",
        parseHTML: (el: HTMLElement) =>
          el.getAttribute("data-format-op") ?? "add",
        renderHTML: (attrs: Record<string, unknown>) =>
          attrs["op"] != null
            ? { "data-format-op": String(attrs["op"]) }
            : {},
      },
      markType: {
        default: "bold",
        parseHTML: (el: HTMLElement) =>
          el.getAttribute("data-mark-type") ?? "bold",
        renderHTML: (attrs: Record<string, unknown>) =>
          attrs["markType"] != null
            ? { "data-mark-type": String(attrs["markType"]) }
            : {},
      },
      markAttrs: {
        default: null,
        parseHTML: (el: HTMLElement) => {
          const raw = el.getAttribute("data-mark-attrs");
          if (!raw) {
            return null;
          }
          try {
            return JSON.parse(raw) as Record<string, unknown>;
          } catch {
            return null;
          }
        },
        renderHTML: (attrs: Record<string, unknown>) =>
          attrs["markAttrs"] != null
            ? { "data-mark-attrs": JSON.stringify(attrs["markAttrs"]) }
            : {},
      },
    };
  },
  parseHTML() {
    return [{ tag: "span[data-suggestion-format]" }];
  },
  renderHTML({ HTMLAttributes }) {
    const authorId =
      typeof HTMLAttributes["data-author-id"] === "string"
        ? HTMLAttributes["data-author-id"]
        : "";
    const slot = this.options.resolveAuthorSlot(authorId);
    return [
      "span",
      mergeAttributes(HTMLAttributes, {
        "data-suggestion-id": HTMLAttributes["data-suggestion-format"],
        class: `sug-span sug-fmt ${slot}`,
      }),
      0,
    ];
  },
});

function leaveTable(view: EditorView, down: boolean, controller?: SuggestModeController): boolean {
  const { selection, schema, doc, tr } = view.state;
  const { $from } = selection;
  if (!view.editable || !selection.empty || $from.depth < 4 || $from.node(1).type.name !== "table") return false;
  // Leave only from the final textblock of the final cell.
  for (let depth = 1; depth < $from.depth; depth++) {
    if ($from.indexAfter(depth) !== $from.node(depth).childCount) return false;
  }
  if (down ? !view.endOfTextblock("down") : $from.parentOffset !== $from.parent.content.size) return false;

  const after = $from.after(1);
  const next = doc.nodeAt(after);
  if (next && next.type !== schema.nodes.paragraph) return false;
  if (!next) {
    const paragraph = schema.node("paragraph");
    if (controller?.getMode() === "suggesting") {
      return suggestRangeEdit(view, controller, after, after, new Slice(Fragment.from(paragraph), 0, 0));
    }
    tr.insert(after, paragraph);
  }
  view.dispatch(tr.setSelection(TextSelection.create(tr.doc, after + 1)).scrollIntoView());
  return true;
}

const createCursor: CursorPluginOptions["createCursor"] = (peerKey, { user }, view, focusPos) => {
  const cursor = document.createElement("span");
  cursor.className = `remote-cursor ${slotClass(user.colorIndex)}`;
  cursor.dataset.peer = peerKey;
  cursor.dataset.user = user.name;
  cursor.contentEditable = "false";
  const flag = document.createElement("span");
  flag.className = "cursor-flag";
  if (isAgentActor(user.id)) {
    render(h(AuthorName, { name: user.name, agent: true }), flag);
  } else {
    flag.textContent = user.name;
  }
  cursor.append(flag);

  // As with the default Loro cursor, put the flag below a wrapped line.
  requestAnimationFrame(() => {
    if (view.isDestroyed || !cursor.isConnected) return;
    const pos = view.state.doc.resolve(Math.min(focusPos, view.state.doc.content.size));
    if (pos.depth && view.coordsAtPos(pos.pos).top - view.coordsAtPos(pos.start()).top > 10) {
      flag.classList.add("flag-below");
    }
  });
  return cursor;
};

export function createLoroCollabExtension(
  doc: LoroDocType,
  ephemeralStore: CursorEphemeralStore,
  suggestController?: SuggestModeController,
): Extension {
  return Extension.create({
    name: "loroCollaboration",
    priority: 1000,
    addProseMirrorPlugins() {
      const plugins: Plugin[] = [];
      if (suggestController) {
        plugins.push(SuggestingModePlugin(suggestController));
      }
      plugins.push(
        LoroSyncPlugin({ doc }),
        CommentHighlightPlugin(),
        LoroUndoPlugin({ doc, mergeInterval: 500 }),
        LoroEphemeralCursorPlugin(ephemeralStore, { createCursor }),
        keymap({
          ArrowDown: (_state, _dispatch, view) => !!view && leaveTable(view, true, suggestController),
          ArrowRight: (_state, _dispatch, view) => !!view && leaveTable(view, false, suggestController),
          "Mod-z": undo,
          "Mod-y": redo,
          "Mod-Shift-z": redo,
        }),
      );
      return plugins;
    },
  });
}

const SuggestionBlockAttributes = Extension.create<SuggestionColorOptions>({
  name: "suggestionBlockAttributes",
  addOptions() {
    return { resolveAuthorSlot: authorSlotFromId };
  },
  addGlobalAttributes() {
    const resolveAuthorSlot = this.options.resolveAuthorSlot;
    return [{
      types: ["paragraph", "heading", "blockquote", "bulletList", "orderedList", "taskList",
        "listItem", "taskItem", "codeBlock", "table", "tableRow", "tableCell", "tableHeader",
        "horizontalRule", "hardBreak", "footnoteReference", "footnoteDefinition", "image"],
      attributes: {
        suggestionBlock: {
          default: null,
          keepOnSplit: false,
          parseHTML: () => null,
          renderHTML: (attrs) => renderSuggestionBlock(attrs.suggestionBlock, resolveAuthorSlot),
        },
      },
    }];
  },
});

interface CodePreview {
  name: string;
  title: string;
  noun: string;
  /** Re-render when the app theme changes. */
  themed: boolean;
  render: (source: string, signal: AbortSignal) => Promise<Element>;
  failure: (error: unknown) => string;
}

const previews = new Map<string, CodePreview>([
  ["mermaid", {
    name: "mermaid",
    title: "Diagram",
    noun: "diagram",
    themed: true,
    render: (source, signal) => renderMermaid(source, document.documentElement.dataset.theme === "dark", signal),
    failure: () => "Could not render this diagram. Open Source to check its syntax.",
  }],
  ["math", {
    name: "math",
    title: "Math",
    noun: "math",
    themed: false,
    render: renderMath,
    failure: (error) => error instanceof MathRenderError ? error.message : "Could not render this equation.",
  }],
]);

export function createParaphEditorExtensions(
  doc: LoroDocType,
  ephemeralStore: CursorEphemeralStore,
  imageUpload: ImageUploadOptions,
  suggestController?: SuggestModeController,
  resolveAuthorSlot: (authorId: string) => string = authorSlotFromId,
) {
  return [
    Document,
    Paragraph,
    Text,
    ParaphImage.configure(imageUpload),
    Heading.configure({ levels: [1, 2, 3, 4, 5, 6] }),
    Bold,
    Italic,
    Strike,
    Code.extend({ inclusive: false }),
    CodeBlock.extend({
      marks: "suggestionInsert suggestionDelete",
      addProseMirrorPlugins() {
        return [...(this.parent?.() ?? []), codeHighlightPlugin()];
      },
      addNodeView() {
        return ({ node, editor, getPos }) => {
          let current = node;
          let sourceOpen = false;
          let pending: AbortController | undefined;
          let timer: ReturnType<typeof setTimeout> | undefined;
          const dom = document.createElement("div");
          const bar = document.createElement("div");
          bar.className = "doc-codebar";
          bar.contentEditable = "false";
          const select = document.createElement("select");
          select.dataset.testid = "codeblock-lang-select";
          select.setAttribute("aria-label", "Code language");
          for (const language of codeLanguages) {
            select.add(new Option(language === "plaintext" ? "Plain text" : language, language));
          }
          const printLabel = document.createElement("span");
          printLabel.className = "code-print-language";
          const toggle = document.createElement("button");
          toggle.type = "button";
          toggle.className = "btn btn-ghost btn-sm";
          bar.append(select, printLabel, toggle);
          const pre = document.createElement("pre");
          const contentDOM = document.createElement("code");
          pre.append(contentDOM);
          const surface = document.createElement("div");
          surface.contentEditable = "false";
          surface.setAttribute("aria-live", "polite");
          dom.append(bar, surface, pre);

          function language() {
            const value: unknown = current.attrs.language;
            return typeof value === "string" && value ? value : "plaintext";
          }
          function canSetLanguage() {
            return editor.isEditable && (!suggestController || suggestController.getMode() === "editing");
          }
          function renderBlock() {
            const attrs = renderSuggestionBlock(current.attrs.suggestionBlock, resolveAuthorSlot);
            dom.className = ["doc-codeblock", attrs.class].filter(Boolean).join(" ");
            for (const name of ["data-suggestion-id", "data-suggestion-block", "data-author-id"] as const) {
              const value = attrs[name];
              if (value) dom.setAttribute(name, value);
              else dom.removeAttribute(name);
            }
            const value = language();
            select.querySelector("[data-current-language]")?.remove();
            if (!codeLanguages.includes(value)) {
              const option = new Option(value, value);
              option.dataset.currentLanguage = "";
              select.add(option);
            }
            select.value = value;
            printLabel.textContent = select.selectedOptions[0]?.text ?? value;
            syncPermission();
          }
          function syncPermission() {
            select.disabled = !canSetLanguage();
          }
          /** Shows the preview or the source and returns the preview to render, if any. */
          function renderSurface() {
            const kind = previews.get(language());
            for (const name of previews.keys()) dom.classList.toggle(`is-${name}`, kind?.name === name);
            toggle.hidden = !kind;
            if (kind) {
              toggle.dataset.testid = `${kind.name}-view-toggle`;
              toggle.textContent = sourceOpen ? kind.title : "Source";
              toggle.setAttribute("aria-label", sourceOpen ? `Show ${kind.noun}` : `Show ${kind.noun} source`);
              surface.className = `${kind.name}-preview`;
              surface.dataset.testid = `${kind.name}-preview`;
            }
            const previewVisible = !!kind && !sourceOpen;
            pre.classList.toggle("preview-surface-hidden", previewVisible);
            surface.classList.toggle("preview-surface-hidden", !previewVisible);
            return previewVisible ? kind : undefined;
          }
          function stopRender() {
            clearTimeout(timer);
            pending?.abort();
          }
          function renderPreview() {
            stopRender();
            const kind = renderSurface();
            if (!kind) return;

            const controller = new AbortController();
            pending = controller;
            const { signal } = controller;
            const source = current.textContent;
            surface.textContent = `Rendering ${kind.noun}…`;
            timer = setTimeout(async () => {
              try {
                const rendered = await kind.render(source, signal);
                if (!signal.aborted) surface.replaceChildren(rendered);
              } catch (error) {
                if (!signal.aborted) {
                  const message = document.createElement("p");
                  message.className = `${kind.name}-error`;
                  message.dataset.testid = `${kind.name}-preview-error`;
                  message.textContent = kind.failure(error);
                  surface.replaceChildren(message);
                }
              }
            }, 100);
          }
          const themeObserver = new MutationObserver(renderPreview);
          function observeTheme() {
            themeObserver.disconnect();
            if (previews.get(language())?.themed) {
              themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
            }
          }
          function revealSourceAtSelection() {
            if (!previews.has(language()) || sourceOpen || !editor.isEditable || !editor.view.hasFocus()) return;
            const pos = getPos();
            const { head } = editor.state.selection;
            if (pos === undefined || head <= pos || head >= pos + current.nodeSize) return;
            sourceOpen = true;
            renderPreview();
          }

          select.addEventListener("change", () => {
            const pos = getPos();
            if (pos === undefined || !canSetLanguage()) {
              select.value = language();
              return;
            }
            editor.view.dispatch(editor.state.tr.setNodeMarkup(pos, undefined, {
              ...current.attrs, language: select.value,
            }));
          });
          toggle.addEventListener("click", () => {
            sourceOpen = !sourceOpen;
            renderPreview();
            const pos = getPos();
            if (sourceOpen && editor.isEditable && pos !== undefined) {
              editor.commands.setTextSelection(pos + 1);
              editor.view.focus();
            }
          });
          editor.on("update", syncPermission);
          editor.on("selectionUpdate", revealSourceAtSelection);
          editor.on("focus", revealSourceAtSelection);
          renderBlock();
          observeTheme();
          renderPreview();

          return {
            dom,
            contentDOM,
            update(next) {
              if (next.type !== current.type) return false;
              const previousLanguage = language();
              const sourceChanged = current.textContent !== next.textContent;
              current = next;
              const languageChanged = previousLanguage !== language();
              if (languageChanged) {
                sourceOpen = false;
                observeTheme();
              }
              renderBlock();
              if (sourceChanged && sourceOpen) surface.replaceChildren();
              if (languageChanged || sourceChanged) renderPreview();
              else renderSurface();
              return true;
            },
            stopEvent(event) {
              return event.target instanceof Node && (bar.contains(event.target) || surface.contains(event.target));
            },
            ignoreMutation(mutation) {
              return mutation.type !== "selection" && !contentDOM.contains(mutation.target);
            },
            destroy() {
              stopRender();
              themeObserver.disconnect();
              editor.off("update", syncPermission);
              editor.off("selectionUpdate", revealSourceAtSelection);
              editor.off("focus", revealSourceAtSelection);
            },
          };
        };
      },
    }),
    Blockquote,
    BulletList,
    OrderedList,
    ListItem,
    TaskList.extend({
      addAttributes() {
        return { start: { default: null, parseHTML: () => null } };
      },
      renderHTML({ node, HTMLAttributes }) {
        return [node.attrs.start == null ? "ul" : "ol",
          mergeAttributes(this.options.HTMLAttributes, HTMLAttributes, { "data-type": this.name }), 0];
      },
    }).configure({ HTMLAttributes: { class: "doc-tasklist" } }),
    TiptapNode.create({
      name: "footnoteReference",
      group: "inline",
      inline: true,
      atom: true,
      addAttributes() { return { label: { default: null, rendered: false } }; },
      renderHTML({ node, HTMLAttributes }) {
        return ["sup", HTMLAttributes, "[^" + String(node.attrs.label) + "]"];
      },
    }),
    TiptapNode.create({
      name: "footnoteDefinition",
      group: "block",
      content: "block*",
      defining: true,
      addAttributes() { return { label: { default: null, rendered: false } }; },
      renderHTML({ node, HTMLAttributes }) {
        return ["aside", HTMLAttributes,
          ["span", { contenteditable: "false" }, "[^" + String(node.attrs.label) + "]:"],
          ["div", 0]];
      },
    }),
    TaskItem.configure({ nested: true }),
    Table.configure({ resizable: false, HTMLAttributes: { class: "doc-table" } }),
    TableRow,
    TableHeader,
    TableCell,
    HorizontalRule,
    HardBreak,
    Link.extend({
      inclusive: false,
      renderHTML(context) {
        const href: unknown = context.HTMLAttributes.href;
        if (typeof href !== "string" || !/^(https?:\/\/|mailto:)/i.test(href)) {
          return ["span", { "data-destination": String(href ?? ""), title: String(href ?? "") }, 0];
        }
        return this.parent!(context);
      },
    }).configure({
      openOnClick: false,
      autolink: true,
    }),
    SuggestionBlockAttributes.configure({ resolveAuthorSlot }),
    SuggestionInsertMark.configure({ resolveAuthorSlot }),
    SuggestionDeleteMark.configure({ resolveAuthorSlot }),
    SuggestionFormatMark.configure({ resolveAuthorSlot }),
    createLoroCollabExtension(doc, ephemeralStore, suggestController),
  ];
}
