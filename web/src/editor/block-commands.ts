import {
  commentPluginKey, cursorToAbsolutePosition, type CursorEphemeralStore, loroSyncPluginKey,
  loroUndoPluginKey, WEAK_NODE_TO_LORO_CONTAINER_MAPPING,
} from "loro-prosemirror";
import { BlockProtection, LoroList, LoroMap } from "loro-prosemirror/wasm";
import type { Node } from "prosemirror-model";
import { Selection, TextSelection } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import type { useCommentsStore } from "../stores/comments";

export function blockStart(doc: Node, index: number) {
  let pos = 0;
  for (let i = 0; i < index; i++) pos += doc.child(i).nodeSize;
  return pos;
}

type Comments = ReturnType<typeof useCommentsStore>;

export function changeBlock(
  view: EditorView, index: number, target: number | null, comments: Comments, presence: CursorEphemeralStore,
) {
  const { state } = view;
  const { doc } = state;
  const sync = loroSyncPluginKey.getState(state);
  if (!sync || !view.editable || index < 0 || index >= doc.childCount ||
      target === index || (target !== null && (target < 0 || target >= doc.childCount))) return;

  const from = blockStart(doc, index);
  const to = from + doc.child(index).nodeSize;
  const boundary = target === null ? from : blockStart(doc, target < index ? target : target + 1);
  const start = Math.min(boundary, to);
  const end = Math.max(boundary, from);
  const blocked = "This change would detach a comment or suggestion.";
  let selectedProtection = BlockProtection.Plain;
  let crossedProtection = BlockProtection.Plain;
  const texts: ReadonlyMap<string, { from: number; to: number }> = sync.textblocks;
  for (const [key, peer] of Object.entries(presence.getAll())) {
    for (const cursor of [peer.anchor, peer.focus]) {
      if (!cursor) continue;
      try {
        if (key === presence.getLocalKey()) continue;
        const id = cursor.containerId();
        let pos = texts.get(id)?.from;
        // Empty paragraphs and inline atoms can hold a list cursor.
        if (pos === undefined && id.endsWith("List")) {
          const [absolute, update] = cursorToAbsolutePosition(cursor, sync.doc, sync.mapping);
          update?.free();
          pos = absolute ?? undefined;
        }
        if (pos === undefined) continue;
        if (pos > from && pos < to) selectedProtection = BlockProtection.RemoteCursor;
        if (pos > start && pos < end) crossedProtection = BlockProtection.RemoteCursor;
      } finally {
        cursor.free();
      }
    }
  }

  // Protect both visible highlights (including drafts) and resolved threads.
  // Neither removal nor insertion may split a multi-block comment.
  function splitsComment(a: number, b: number) {
    if (a < boundary && b > boundary) return true;
    if (a < to && b > from) {
      if (target === null || a < from || b > to) return true;
      selectedProtection = BlockProtection.Comment;
    }
    if (a < end && b > start) crossedProtection = BlockProtection.Comment;
    return false;
  }
  for (const range of commentPluginKey.getState(state)?.ranges.values() ?? []) {
    if (range.kind === "range" && splitsComment(range.from, range.to)) return blocked;
  }
  for (const thread of comments.threads.values()) {
    const first = thread.startContainerId && texts.get(thread.startContainerId);
    const last = thread.endContainerId && texts.get(thread.endContainerId);
    if (first && last ? splitsComment(first.from, last.to)
      : (first && splitsComment(first.from, first.to)) || (last && splitsComment(last.from, last.to))) return blocked;
  }
  const selected = doc.child(index);
  const selectedId = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(selected);
  const list = sync.doc.getMap("doc").get("children");
  if (!(list instanceof LoroList) || list.length !== doc.childCount) return "Wait for the document to sync.";
  const block = list.get(index);
  if (!(block instanceof LoroMap) || block.id !== selectedId) return "The block has changed. Try again.";

  const { anchor, head } = state.selection;
  const undo = loroUndoPluginKey.getState(state);
  undo?.recordNewCheckpoint();
  try {
    sync.doc.editBlock(index, target ?? undefined, selectedProtection, crossedProtection);
  } catch (error) {
    return error instanceof Error ? error.message.replace(/^invalid input: /, "") : "Could not change the block.";
  }
  // The synchronous Loro subscription has installed the new projection.
  const tr = view.state.tr;
  const moved = blockStart(tr.doc, Math.min(target ?? index, tr.doc.childCount - 1));
  if (target !== null && state.selection instanceof TextSelection &&
      state.selection.from > from && state.selection.to < to) {
    tr.setSelection(TextSelection.create(tr.doc, moved + anchor - from, moved + head - from));
  } else {
    tr.setSelection(Selection.near(tr.doc.resolve(Math.min(moved + 1, tr.doc.content.size))));
  }
  view.dispatch(tr.scrollIntoView());
  view.focus();
}
