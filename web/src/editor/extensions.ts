import { ParaphImage, type ImageUploadOptions } from "./image-upload";
import { Extension, Mark as TiptapMark, mergeAttributes } from "@tiptap/core";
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
import { Plugin, PluginKey } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import type {
  WasmSuggestFormatMarkType,
  WasmSuggestFormatOp,
} from "../wasm/bridge";

import {
  renderSuggestionBlock, suggestJoin, suggestRangeEdit, suggestSplit,
  type SuggestModeController,
} from "./editor-suggestions";

import { authorSlotFromId } from "../utils/presentation";

const suggestingModePluginKey = new PluginKey("paraphSuggestingMode");

function runSuggestTextEdit(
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
  const op: WasmSuggestFormatOp = hasExistingMark ? "remove" : "add";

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
    return commonSuggestionMarkAttributes("data-suggestion-delete");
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
        LoroEphemeralCursorPlugin(ephemeralStore),
        keymap({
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
        "horizontalRule", "hardBreak"],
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
      addNodeView() {
        return ({ node }) => {
          const dom = document.createElement("div");
          function renderBlock(current: typeof node) {
            const attrs = renderSuggestionBlock(current.attrs.suggestionBlock, resolveAuthorSlot);
            dom.className = ["doc-codeblock", attrs.class].filter(Boolean).join(" ");
            for (const name of ["data-suggestion-id", "data-suggestion-block", "data-author-id"] as const) {
              const value = attrs[name];
              if (value) dom.setAttribute(name, value);
              else dom.removeAttribute(name);
            }
          }
          renderBlock(node);
          const bar = document.createElement("div");
          bar.className = "doc-codebar";
          bar.contentEditable = "false";
          const label = (language: unknown) =>
            typeof language === "string" && language ? language : "Code";
          bar.textContent = label(node.attrs.language);
          const pre = document.createElement("pre");
          const contentDOM = document.createElement("code");
          pre.append(contentDOM);
          dom.append(bar, pre);
          return {
            dom,
            contentDOM,
            update(next) {
              if (next.type !== node.type) return false;
              bar.textContent = label(next.attrs.language);
              renderBlock(next);
              return true;
            },
            ignoreMutation(mutation) {
              return bar.contains(mutation.target);
            },
          };
        };
      },
    }),
    Blockquote,
    BulletList,
    OrderedList,
    ListItem,
    TaskList.configure({ HTMLAttributes: { class: "doc-tasklist" } }),
    TaskItem.configure({ nested: true }),
    Table.configure({ resizable: false, HTMLAttributes: { class: "doc-table" } }),
    TableRow,
    TableHeader,
    TableCell,
    HorizontalRule,
    HardBreak,
    Link.extend({ inclusive: false }).configure({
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
