import {
  CHILDREN_KEY, ROOT_DOC_KEY, WEAK_NODE_TO_LORO_CONTAINER_MAPPING,
  getSuggestionBlock, loroSyncPluginKey,
  safeSetSelection, type WasmBlockConversion, type WasmNodeAttrs,
} from "loro-prosemirror";
import { type LoroDoc, LoroList, LoroMap, type ContainerID, type WasmSuggestOpResult } from "loro-prosemirror/wasm";
import { Fragment, Slice, type Node } from "prosemirror-model";
import { Selection } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import type { EditorInteractionMode } from "loro-prosemirror";
import type { WasmSuggestFormatMarkType, WasmSuggestFormatOp } from "../wasm/bridge";

import { authorSlotFromId } from "../utils/presentation";

export interface SuggestModeController {
  getMode: () => EditorInteractionMode;
  applyTextEdit: (
    containerId: ContainerID, start: number, end: number, text: string,
  ) => WasmSuggestOpResult | null;
  applyFormatEdit: (
    containerId: ContainerID, start: number, end: number, mark: WasmSuggestFormatMarkType,
    op: WasmSuggestFormatOp, attrs?: Record<string, unknown> | null,
  ) => WasmSuggestOpResult | null;
  applyBlockEdit: (operation: (actor: string, id: string, now: number) => WasmSuggestOpResult) => WasmSuggestOpResult | null;
}

export const suggestionSelector = "[data-suggestion-id]";

export function suggestionId() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  let time = BigInt(Date.now());
  for (let i = 5; i >= 0; i -= 1) {
    bytes[i] = Number(time & 255n);
    time >>= 8n;
  }
  bytes[6] = ((bytes[6] ?? 0) & 15) | 0x70;
  bytes[8] = ((bytes[8] ?? 0) & 63) | 0x80;
  return `sug_${Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

export function renderSuggestionBlock(
  value: unknown,
  resolveAuthorSlot: (authorId: string) => string = authorSlotFromId,
) {
  const marker = getSuggestionBlock(value);
  return marker ? {
    "data-suggestion-id": marker.id,
    "data-suggestion-block": marker.op,
    "data-author-id": marker.authorId,
    class: `sug-block ${resolveAuthorSlot(marker.authorId)}`,
  } : {};
}

export function suggestionRange(doc: Node, id: string) {
  let from = Infinity;
  let to = -Infinity;
  doc.descendants((node, pos) => {
    if (getSuggestionBlock(node.attrs.suggestionBlock)?.id === id ||
        node.marks.some((mark) => mark.type.name.startsWith("suggestion") && mark.attrs.id === id)) {
      from = Math.min(from, pos);
      to = Math.max(to, pos + node.nodeSize);
    }
  });
  return from < to ? { from, to } : null;
}

function blockList(doc: LoroDoc, root: Node, parent: Node) {
  const id = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(parent);
  const map = parent === root ? doc.getMap(ROOT_DOC_KEY) : id && doc.getContainerById(id);
  const list = map instanceof LoroMap ? map.get(CHILDREN_KEY) : undefined;
  return list instanceof LoroList && list.length === parent.childCount ? list : null;
}

function selectInserted(view: EditorView, id: string, end = false, offset = 0) {
  const blocks: number[] = [];
  view.state.doc.descendants((node, pos) => {
    const marker = getSuggestionBlock(node.attrs.suggestionBlock);
    if (marker?.id === id && (marker.op === "insert" || marker.op === "split")) {
      blocks.push(end ? pos + node.nodeSize : pos + 1 + offset);
      return false;
    }
    return true;
  });
  const pos = end ? blocks.at(-1) : blocks[0];
  if (pos !== undefined) {
    const selection = Selection.near(view.state.doc.resolve(pos), end ? -1 : 1);
    view.dispatch(view.state.tr.setSelection(selection).scrollIntoView());
  }
}

export function suggestSplit(view: EditorView, controller: SuggestModeController) {
  const { $from, empty } = view.state.selection;
  const sync = loroSyncPluginKey.getState(view.state);
  const id = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get($from.parent);
  if (!sync || !id || !empty || $from.parent.type.name !== "paragraph") return true;
  const result = controller.applyBlockEdit((actor, sugId, now) =>
    sync.doc.suggestSplitParagraph(id, $from.parentOffset, actor, sugId, now),
  );
  if (result) {
    view.state.doc.descendants((node, pos) => {
      const marker = getSuggestionBlock(node.attrs.suggestionBlock);
      if (marker?.id === result.sugId && marker.op === "split") safeSetSelection(view, pos + 1);
    });
  }
  return true;
}

export function suggestJoin(view: EditorView, controller: SuggestModeController, backward: boolean) {
  const { $from } = view.state.selection;
  const sync = loroSyncPluginKey.getState(view.state);
  if (!sync || $from.depth === 0) return true;
  const parent = $from.node($from.depth - 1);
  const index = $from.index($from.depth - 1) - Number(backward);
  const left = parent.maybeChild(index);
  const right = parent.maybeChild(index + 1);
  if (!left || !right || ![left, right].every((node) => ["paragraph", "heading"].includes(node.type.name))) return true;
  const id = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(left);
  if (!id) return true;
  const result = controller.applyBlockEdit((actor, sugId, now) =>
    sync.doc.suggestJoinBlocks(id, actor, sugId, now),
  );
  if (result) selectInserted(view, result.sugId, false, left.content.size);
  return true;
}

export function suggestBlockStyle(
  view: EditorView,
  controller: SuggestModeController,
  type: WasmBlockConversion,
  attrs: WasmNodeAttrs,
) {
  const { doc, selection: { $from, $to } } = view.state;
  const sync = loroSyncPluginKey.getState(view.state);
  let depth = $from.sharedDepth($to.pos);
  if ($from.node(depth).isTextblock) depth -= 1;
  const parent = $from.node(depth);
  const list = sync && blockList(sync.doc, doc, parent);
  if (!sync || !list) return;
  const start = $from.index(depth);
  const end = $to.indexAfter(depth);
  if (start >= end) return;
  const originals = Array.from({ length: end - start }, (_, index) => parent.child(start + index));
  const schema = view.state.schema;
  const item = type === "taskList" ? schema.nodes.taskItem
    : type === "bulletList" || type === "orderedList" ? schema.nodes.listItem : undefined;
  if (item && originals.some((node) => node.type.name !== "paragraph")) {
    const paragraph = schema.nodes.paragraph;
    const target = schema.nodes[type];
    if (!paragraph || !target) return;
    const listItems = originals.map((node) => item.create(null, node.type.name === "paragraph"
      ? node
      : node.type.name === "heading" ? paragraph.create(null, node.content) : [paragraph.create(), node]));
    controller.applyBlockEdit((actor, id, now) =>
      replaceBlocks(sync.doc, list, start, end, [target.create(attrs, listItems)], actor, id, now, true));
    return;
  }
  controller.applyBlockEdit((actor, id, now) => sync.doc.suggestBlockAttr(list.id, start, end, type, attrs, actor, id, now));
}

function cleanClipboard(node: Node): Node {
  if (node.isText) return node.mark(node.marks.filter((mark) => !mark.type.name.startsWith("suggestion")));
  return node.type.create({ ...node.attrs, suggestionBlock: null },
    Fragment.from(Array.from({ length: node.childCount }, (_, index) => cleanClipboard(node.child(index)))),
    node.marks);
}

function replaceBlocks(
  doc: LoroDoc, list: LoroList, start: number, end: number, blocks: Node[],
  actor: string, id: string, now: number, isFormatting = false,
): WasmSuggestOpResult {
  const clean = blocks.map((node) => cleanClipboard(node).toJSON());
  if (start === end) return doc.suggestInsertBlocks(list.id, start, clean, actor, id, now);
  if (!clean.length) return doc.suggestDeleteMultiblock(list.id, start, end, actor, id, now);
  return doc.suggestReplaceBlocks(list.id, start, end, clean, isFormatting, actor, id, now);
}

export function suggestRangeEdit(
  view: EditorView, controller: SuggestModeController, from: number, to: number, slice = Slice.empty,
): boolean {
  const { state } = view;
  const sync = loroSyncPluginKey.getState(state);
  if (!sync) return true;
  const $from = state.doc.resolve(from);
  let depth = $from.sharedDepth(to);
  if ($from.node(depth).isTextblock) depth -= 1;
  const parent = $from.node(depth);
  const list = blockList(sync.doc, state.doc, parent);
  if (!list) return true;

  const clean = new Slice(Fragment.from(Array.from({ length: slice.content.childCount }, (_, index) =>
    cleanClipboard(slice.content.child(index)))), slice.openStart, slice.openEnd);
  const tr = state.tr.replaceRange(from, to, clean);
  if (!tr.docChanged) return true;
  const parentPos = depth === 0 ? 0 : $from.before(depth);
  const next = depth === 0 ? tr.doc : tr.doc.nodeAt(parentPos);
  if (!next || next.type !== parent.type) return true;
  let start = 0;
  let tail = 0;
  while (start < Math.min(parent.childCount, next.childCount) && parent.child(start).eq(next.child(start))) start += 1;
  while (tail < Math.min(parent.childCount, next.childCount) - start &&
      parent.child(parent.childCount - 1 - tail).eq(next.child(next.childCount - 1 - tail))) tail += 1;
  const end = parent.childCount - tail;
  const blocks = Array.from({ length: next.childCount - start - tail }, (_, index) => next.child(start + index));
  if (start === end && !blocks.length) return true;
  const result = controller.applyBlockEdit((actor, id, now) =>
    replaceBlocks(sync.doc, list, start, end, blocks, actor, id, now));
  if (result && blocks.length) selectInserted(view, result.sugId, Boolean(slice.content.size));
  return true;
}
