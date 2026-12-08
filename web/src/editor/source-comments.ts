import { Cursor, LoroList, LoroMap, LoroText, type LoroDoc, type ResolvedCommentSpan } from "loro-prosemirror/wasm";
import { commentBodyPreview } from "./comment-markdown";
import type { CommentThread } from "../api/client";

function collectText(node: LoroMap, texts: LoroText[]) {
  const children = node.get("children");
  if (!(children instanceof LoroList)) return;
  for (let index = 0; index < children.length; index++) {
    const child = children.get(index);
    if (child instanceof LoroMap) collectText(child, texts);
    else if (child instanceof LoroText) texts.push(child);
  }
}

function resolveBoundary(doc: LoroDoc, encoded: string) {
  try {
    const cursor = Cursor.decode(Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0)));
    try {
      const { offset, update } = doc.getCursorPos(cursor);
      update?.free();
      return { containerId: cursor.containerId(), offset };
    } finally {
      cursor.free();
    }
  } catch {
    // A comment event can arrive before the corresponding text update.
    return null;
  }
}

export function resolveSourceComments(doc: LoroDoc, threads: Iterable<CommentThread>): ResolvedCommentSpan[] {
  const texts: LoroText[] = [];
  collectText(doc.getMap("doc"), texts);
  const positions = new Map(texts.map((text, index) => [text.id, index]));
  const spans: ResolvedCommentSpan[] = [];
  for (const thread of threads) {
    const root = thread.messages[0];
    if (thread.status !== "open" || thread.anchorOrphaned || !root || !thread.startCursor || !thread.endCursor) continue;
    const start = resolveBoundary(doc, thread.startCursor);
    const end = resolveBoundary(doc, thread.endCursor);
    const first = start && positions.get(start.containerId);
    const last = end && positions.get(end.containerId);
    if (!start || !end || first == null || last == null) continue;
    const bodyPreview = commentBodyPreview(root.bodyMd);
    for (let i = first; i <= last; i++) {
      const text = texts[i];
      if (!text) continue;
      const startUtf16 = i === first ? start.offset : 0;
      const endUtf16 = i === last ? end.offset : text.length;
      if (startUtf16 >= endUtf16) continue;
      spans.push({
        commentId: thread.id,
        containerId: text.id,
        startUtf16,
        endUtf16,
        authorName: root.displayName,
        bodyPreview,
      });
    }
  }
  return spans;
}
