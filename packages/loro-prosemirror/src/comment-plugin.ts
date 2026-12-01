import { Plugin, PluginKey, type EditorState } from "prosemirror-state";
import { Decoration, DecorationSet } from "prosemirror-view";
import { loroSyncPluginKey, type LoroSyncPluginState, type MountedText } from "./sync-plugin-key";
import { Cursor, type ContainerID } from "./wasm";

export interface CommentAnchor {
  startCursor: string;
  endCursor: string;
  startContainerId: ContainerID;
  endContainerId: ContainerID;
  quotedText: string;
}

export interface CommentSpan {
  id: string;
  anchor: Pick<CommentAnchor, "startCursor" | "endCursor" | "quotedText"> | null;
  draft?: boolean;
}

export type CommentRange = { kind: "range"; from: number; to: number } | { kind: "orphaned" };

export interface CommentHighlights {
  spans: readonly CommentSpan[];
  activeId: string | null;
}

interface Endpoint {
  id: ContainerID;
  offset: number;
  blockText: string;
  from: number;
}

interface ResolvedAnchor {
  start: Endpoint;
  end: Endpoint;
  quotedText: string;
}

interface CachedAnchor {
  source: CommentSpan["anchor"];
  resolved: ResolvedAnchor | null;
  hadRange: boolean;
  replacement?: CommentAnchor;
}

interface HighlightState {
  input: CommentHighlights;
  cache: Map<string, CachedAnchor>;
  ranges: ReadonlyMap<string, CommentRange>;
  decorations: DecorationSet;
  refreshed: ReadonlyMap<string, CommentAnchor>;
}

export const commentPluginKey = new PluginKey<HighlightState>("comment-highlights");

function encodeBoundary(part: MountedText, offset: number, side: -1 | 1): string | null {
  const cursor = part.text.getCursor(offset, side);
  if (!cursor) return null;
  try {
    return btoa(String.fromCharCode(...cursor.encode()));
  } finally {
    cursor.free();
  }
}

function anchorAt(
  start: MountedText, end: MountedText, from: number, to: number, quotedText: string,
): CommentAnchor | null {
  const startCursor = encodeBoundary(start, from - start.from, 1);
  const endCursor = encodeBoundary(end, to - end.from, -1);
  if (!startCursor || !endCursor) return null;
  return {
    startCursor,
    endCursor,
    startContainerId: start.text.id,
    endContainerId: end.text.id,
    quotedText,
  };
}

export function captureCommentAnchor(
  state: EditorState, { from, to }: { from: number; to: number } = state.selection,
): CommentAnchor | null {
  const sync = loroSyncPluginKey.getState(state);
  if (!sync || from === to) return null;
  let start: MountedText | undefined;
  let end: MountedText | undefined;
  for (const part of sync.textblocks.values()) {
    if (part.to > part.from && part.to > from && part.from < to) {
      start ??= part;
      end = part;
    }
  }
  if (!start || !end) return null;
  const first = Math.max(start.from, from);
  const last = Math.min(end.to, to);
  return anchorAt(start, end, first, last, state.doc.textBetween(first, last, "\n"));
}

type Boundary = { part: MountedText; offset: number } | null;

function resolveBoundary(encoded: string, sync: LoroSyncPluginState): Boundary {
  const cursor = Cursor.decode(Uint8Array.from(atob(encoded), (ch) => ch.charCodeAt(0)));
  try {
    const id = cursor.containerId();
    if (!sync.doc.isContainerReachable(id)) return null;
    const part = sync.textblocks.get(id);
    if (!part) throw new Error("Reachable comment text is not mounted");
    const pos = sync.doc.getCursorPos(cursor);
    try {
      return { part, offset: pos.offset };
    } finally {
      pos.free();
    }
  } finally {
    cursor.free();
  }
}

function snapshot(boundary: NonNullable<Boundary>, blockText: (part: MountedText) => string): Endpoint {
  return {
    id: boundary.part.text.id,
    offset: boundary.offset,
    blockText: blockText(boundary.part),
    from: boundary.part.from,
  };
}

function recoverBoundary(
  endpoint: Endpoint, surviving: Boundary, added: ReadonlyMap<string, MountedText[]>,
): Boundary {
  if (surviving) return surviving;
  let match: MountedText | undefined;
  let nearest = Infinity;
  for (const part of added.get(endpoint.blockText) ?? []) {
    const distance = Math.abs(part.from - endpoint.from);
    if (distance < nearest) {
      match = part;
      nearest = distance;
    } else if (distance === nearest) {
      match = undefined;
    }
  }
  return match ? { part: match, offset: endpoint.offset } : null;
}

function sameSource(a: CommentSpan["anchor"], b: CommentSpan["anchor"]): boolean {
  return a?.startCursor === b?.startCursor && a?.endCursor === b?.endCursor;
}

export function CommentHighlightPlugin(): Plugin<HighlightState> {
  return new Plugin<HighlightState>({
    key: commentPluginKey,
    state: {
      init: () => ({
        input: { spans: [], activeId: null },
        cache: new Map(),
        ranges: new Map(),
        decorations: DecorationSet.empty,
        refreshed: new Map(),
      }),
      apply(tr, prev, oldState, state) {
        const input: CommentHighlights | undefined = tr.getMeta(commentPluginKey);
        const sync = loroSyncPluginKey.getState(state);
        const oldSync = loroSyncPluginKey.getState(oldState);
        if (!sync || (!input && sync.textblocks === oldSync?.textblocks)) {
          return {
            ...prev,
            refreshed: new Map(),
            decorations: prev.decorations.map(tr.mapping, tr.doc),
          };
        }

        const next = input ?? prev.input;
        const ranges = new Map<string, CommentRange>();
        const cache = new Map<string, CachedAnchor>();
        const refreshed = new Map<string, CommentAnchor>();
        const decorations: Decoration[] = [];
        const textByBlock = new Map<MountedText, string>();
        function blockText(part: MountedText): string {
          const cached = textByBlock.get(part);
          if (cached !== undefined) return cached;
          const text = part.text.toString();
          textByBlock.set(part, text);
          return text;
        }
        const added = new Map<string, MountedText[]>();
        if (sync.undoRestoredText) {
          for (const [id, part] of sync.textblocks) {
            if (oldSync?.textblocks.has(id)) continue;
            const text = blockText(part);
            const matches = added.get(text);
            if (matches) matches.push(part);
            else added.set(text, [part]);
          }
        }

        for (const span of next.spans) {
          ranges.set(span.id, { kind: "orphaned" });
          const previous = prev.cache.get(span.id);
          const cached = previous && sameSource(previous.source, span.anchor) ? previous : undefined;
          let resolved = cached?.resolved ?? null;
          let hadRange = cached?.hadRange ?? false;
          let replacement = cached?.replacement;
          const anchor = replacement ?? span.anchor;
          if (!anchor) continue;
          try {
            let start = resolveBoundary(anchor.startCursor, sync);
            let end = resolveBoundary(anchor.endCursor, sync);
            if (resolved && added.size > 0 && (!start || !end)) {
              const restoredStart = recoverBoundary(resolved.start, start, added);
              const restoredEnd = recoverBoundary(resolved.end, end, added);
              if (restoredStart && restoredEnd) {
                const from = restoredStart.part.from + restoredStart.offset;
                const to = restoredEnd.part.from + restoredEnd.offset;
                if (from < to && tr.doc.textBetween(from, to, "\n") === resolved.quotedText) {
                  const recovered = anchorAt(restoredStart.part, restoredEnd.part, from, to, anchor.quotedText);
                  if (recovered) {
                    replacement = recovered;
                    start = restoredStart;
                    end = restoredEnd;
                    refreshed.set(span.id, recovered);
                  }
                }
              }
            }

            if (start || end) {
              const from = start ? start.part.from + start.offset : end?.part.from ?? 0;
              const to = end ? end.part.from + end.offset : start?.part.to ?? 0;
              if (from < to) {
                if (start && end) {
                  resolved = { start: snapshot(start, blockText), end: snapshot(end, blockText), quotedText: tr.doc.textBetween(from, to, "\n") };
                }
                hadRange = true;
                ranges.set(span.id, { kind: "range", from, to });
                const classes = ["comment-highlight"];
                if (span.draft) classes.push("comment-highlight-draft");
                if (span.id === next.activeId) classes.push("comment-highlight-active");
                decorations.push(Decoration.inline(from, to, {
                  nodeName: "span",
                  class: classes.join(" "),
                  "data-comment-id": span.id,
                }));
              }
            }
          } catch {
            // A cursor can fail to resolve after its history is discarded.
          }
          cache.set(span.id, { source: span.anchor, resolved, hadRange, replacement });
        }

        return { input: next, ranges, cache, decorations: DecorationSet.create(tr.doc, decorations), refreshed };
      },
    },
    props: {
      decorations: (state) => commentPluginKey.getState(state)?.decorations,
    },
  });
}
