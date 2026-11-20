import {
  type Container,
  type ContainerID,
  Cursor,
  LoroList,
  LoroMap,
  LoroText,
} from "loro-crdt";
import { Node } from "prosemirror-model";
import {
  EditorState,
  Plugin,
  PluginKey,
  Selection,
  TextSelection,
} from "prosemirror-state";
import {
  Decoration,
  type DecorationAttrs,
  DecorationSet,
  type EditorView,
} from "prosemirror-view";

import {
  CHILDREN_KEY,
  type LoroDocType,
  type LoroNode,
  type LoroNodeMapping,
  WEAK_NODE_TO_LORO_CONTAINER_MAPPING,
} from "../lib";
import {
  loroSyncPluginKey,
  type LoroSyncPluginState,
} from "../sync-plugin-key";

export type DocRole = "view" | "comment" | "suggest" | "edit" | "owner";
export type EditorInteractionMode = "editing" | "suggesting" | "viewing";

export type CursorUser = {
  id: string;
  name: string;
  colorIndex: number;
  avatarUrl: string | null;
};

export interface CursorPresenceState {
  anchor?: Cursor;
  focus?: Cursor;
  user: CursorUser;
  role: DocRole;
  mode: EditorInteractionMode;
  activeThreadId: string | null;
}

export interface CursorPresenceStore {
  getLocalKey(): string;
  getAll(): Record<string, CursorPresenceState>;
  getLocal(): CursorPresenceState | undefined;
  setLocalCursor(anchor?: Cursor, focus?: Cursor): void;
  subscribe(listener: (by: "local" | "import" | "timeout") => void): () => void;
}

export interface CursorPluginOptions {
  getSelection?: (state: EditorState) => Selection;
  createCursor?: (
    peerKey: string,
    presence: CursorPresenceState,
    view: EditorView,
    focusPos: number,
  ) => HTMLElement;
  createSelection?: (
    peerKey: string,
    presence: CursorPresenceState,
  ) => DecorationAttrs;
}

function authorPaletteClass(colorIndex: number): string {
  const normalized = ((Math.trunc(colorIndex) % 8) + 8) % 8;
  return `a${normalized + 1}`;
}

function defaultCreateCursorElement(
  peerKey: string,
  presence: CursorPresenceState,
  view: EditorView,
  focusPos: number,
): HTMLElement {
  const slotClass = authorPaletteClass(presence.user.colorIndex);
  const cursor = document.createElement("span");
  cursor.className = `remote-cursor ${slotClass}`;
  cursor.setAttribute("data-peer", peerKey);
  cursor.setAttribute("data-user", presence.user.name);
  cursor.setAttribute("contenteditable", "false");

  const flag = document.createElement("span");
  flag.className = "cursor-flag";
  flag.textContent = presence.user.name;
  cursor.appendChild(flag);

  requestAnimationFrame(() => {
    if (view.isDestroyed || !cursor.isConnected) {
      return;
    }
    try {
      const safePos = Math.max(0, Math.min(view.state.doc.content.size, focusPos));
      const $pos = view.state.doc.resolve(safePos);
      if ($pos.depth >= 1) {
        const blockStart = $pos.start($pos.depth);
        const startCoords = view.coordsAtPos(blockStart);
        const caretCoords = view.coordsAtPos(safePos);
        if (caretCoords.top - startCoords.top > 10) {
          flag.classList.add("flag-below");
        }
      }
    } catch {
      // Keep default top placement if coordinates are transiently unavailable.
    }
  });

  return cursor;
}

export const createCursorPlugin = (
  pluginKey: PluginKey<{ presenceUpdated: boolean }>,
  store: CursorPresenceStore,
  options: CursorPluginOptions = {},
): Plugin<DecorationSet> => {
  const getSelection = options.getSelection ?? ((state) => state.selection);
  const createSelection =
    options.createSelection ??
    ((peerKey, presence) => ({
      class: `loro-selection ${authorPaletteClass(presence.user.colorIndex)}`,
      "data-peer": peerKey,
      style: "background-color: var(--abg); border-radius: 2px;",
    }));
  const createCursor = options.createCursor ?? defaultCreateCursorElement;

  const plugin: Plugin<DecorationSet> = new Plugin<DecorationSet>({
    key: pluginKey,
    state: {
      init(_, state) {
        return createDecorations(
          state,
          store,
          createSelection,
          createCursor,
        );
      },
      apply(tr, prevState, _oldState, newState) {
        const loroState = loroSyncPluginKey.getState(newState);
        const syncMeta = tr.getMeta(loroSyncPluginKey) as
          | { type?: string }
          | undefined;
        const cursorMeta = tr.getMeta(pluginKey) as
          | { presenceUpdated: boolean }
          | undefined;
        if (
          (loroState && loroState.changedBy !== "local") ||
          syncMeta?.type === "non-local-updates" ||
          syncMeta?.type === "update-state" ||
          cursorMeta?.presenceUpdated
        ) {
          return createDecorations(
            newState,
            store,
            createSelection,
            createCursor,
          );
        }

        return prevState.map(tr.mapping, tr.doc);
      },
    },
    props: {
      decorations: (state) => plugin.getState(state),
    },
    view: (view) => {
      let lastSentAt = 0;
      let throttleTimer: ReturnType<typeof setTimeout> | null = null;

      const dispatchPresenceRefresh = () => {
        if (view.isDestroyed) {
          return;
        }
        const tr = view.state.tr.setMeta(pluginKey, {
          presenceUpdated: true,
        });
        view.dispatch(tr);
      };

      const storeListener = (origin: "local" | "import" | "timeout") => {
        if (origin !== "local") {
          setTimeout(dispatchPresenceRefresh, 0);
        }
      };

      const flushLocalCursor = () => {
        throttleTimer = null;
        if (view.isDestroyed) {
          return;
        }
        const loroState = loroSyncPluginKey.getState(view.state);
        if (loroState?.doc == null) {
          return;
        }

        const selection = getSelection(view.state);
        const { anchor, focus } = convertPmSelectionToCursors(
          view.state.doc,
          selection,
          loroState,
        );
        if (!anchor && !focus) {
          return;
        }

        const current = store.getLocal();
        if (
          current == null ||
          !cursorEq(current.anchor, anchor) ||
          !cursorEq(current.focus, focus)
        ) {
          lastSentAt = Date.now();
          store.setLocalCursor(anchor, focus);
        }
      };

      const scheduleCursorUpdate = () => {
        const elapsed = Date.now() - lastSentAt;
        if (elapsed >= 50) {
          if (throttleTimer !== null) {
            clearTimeout(throttleTimer);
            throttleTimer = null;
          }
          flushLocalCursor();
        } else if (throttleTimer === null) {
          throttleTimer = setTimeout(flushLocalCursor, 50 - elapsed);
        }
      };

      const unsubscribe = store.subscribe(storeListener);
      view.dom.addEventListener("focusin", scheduleCursorUpdate);

      // Publish initial cursor position once LoroSyncPlugin finishes mounting.
      const initTimer = setTimeout(scheduleCursorUpdate, 10);

      return {
        update: scheduleCursorUpdate,
        destroy: () => {
          clearTimeout(initTimer);
          if (throttleTimer !== null) {
            clearTimeout(throttleTimer);
          }
          view.dom.removeEventListener("focusin", scheduleCursorUpdate);
          unsubscribe();
        },
      };
    },
  });

  return plugin;
};

function createDecorations(
  state: EditorState,
  store: CursorPresenceStore,
  createSelection: (
    peerKey: string,
    presence: CursorPresenceState,
  ) => DecorationAttrs,
  createCursor: (
    peerKey: string,
    presence: CursorPresenceState,
    view: EditorView,
    focusPos: number,
  ) => HTMLElement,
): DecorationSet {
  const loroState = loroSyncPluginKey.getState(state);
  if (!loroState) {
    return DecorationSet.create(state.doc, []);
  }

  const all = store.getAll();
  const localKey = store.getLocalKey();
  const doc = loroState.doc;
  const docSize = state.doc.content.size;
  const decorations: Decoration[] = [];

  for (const [peerKey, presence] of Object.entries(all)) {
    if (peerKey === localKey || presence.mode === "viewing") {
      continue;
    }
    if (!presence.focus) {
      continue;
    }

    const [rawFocusPos] = cursorToAbsolutePosition(
      presence.focus,
      doc,
      loroState.mapping,
    );
    if (rawFocusPos === null) {
      continue;
    }
    const focusPos = Math.max(0, Math.min(docSize, rawFocusPos));

    decorations.push(
      Decoration.widget(
        focusPos,
        (view) => createCursor(peerKey, presence, view, focusPos),
        {
          key: `cursor:${peerKey}:${presence.user.name}:${presence.user.colorIndex}:${focusPos}`,
          side: -1,
        },
      ),
    );

    if (presence.anchor && !cursorEq(presence.anchor, presence.focus)) {
      const [rawAnchorPos] = cursorToAbsolutePosition(
        presence.anchor,
        doc,
        loroState.mapping,
      );
      if (rawAnchorPos !== null) {
        const anchorPos = Math.max(0, Math.min(docSize, rawAnchorPos));
        const from = Math.min(anchorPos, focusPos);
        const to = Math.max(anchorPos, focusPos);
        if (from < to) {
          decorations.push(
            Decoration.inline(from, to, createSelection(peerKey, presence)),
          );
        }
      }
    }
  }

  return DecorationSet.create(state.doc, decorations);
}

export function convertPmSelectionToCursors(
  pmRootNode: Node,
  selection: Selection,
  loroState: LoroSyncPluginState,
): { anchor: Cursor | undefined; focus: Cursor | undefined } {
  const anchor = absolutePositionToCursor(
    pmRootNode,
    selection.anchor,
    loroState.doc,
    loroState.mapping,
  );
  const focus =
    selection.head === selection.anchor
      ? anchor
      : absolutePositionToCursor(
          pmRootNode,
          selection.head,
          loroState.doc,
          loroState.mapping,
        );
  return { anchor, focus };
}

function getContainerIdByNode(
  map: Map<ContainerID, Node | Node[]>,
  searchValue: Node,
): ContainerID | undefined {
  for (const [key, value] of map.entries()) {
    if (value === searchValue) {
      return key;
    }
  }
  return undefined;
}

export function absolutePositionToCursor(
  pmRootNode: Node,
  rawPos: number,
  doc: LoroDocType,
  mapping: LoroNodeMapping,
): Cursor | undefined {
  const clamped = Math.max(0, Math.min(pmRootNode.content.size, rawPos));
  let resolved = pmRootNode.resolve(clamped);
  if (!resolved.parent.isTextblock) {
    const near = TextSelection.near(resolved);
    resolved = pmRootNode.resolve(near.anchor);
    if (!resolved.parent.isTextblock) {
      return undefined;
    }
  }

  const nodeParent = resolved.parent;
  const offset = resolved.parentOffset;

  const loroId =
    WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(nodeParent) ??
    getContainerIdByNode(mapping, nodeParent);
  if (!loroId) {
    return undefined;
  }

  const container = doc.getContainerById(loroId);
  if (!(container instanceof LoroMap)) {
    return undefined;
  }
  const loroMap = container as LoroNode;
  const children = loroMap.get(CHILDREN_KEY);
  if (!(children instanceof LoroList)) {
    return undefined;
  }
  if (children.length === 0) {
    return children.getCursor(0);
  }

  let index = offset;
  for (let childIndex = 0; childIndex < children.length; childIndex += 1) {
    const child = children.get(childIndex);
    if (child instanceof LoroText) {
      if (index <= child.length) {
        return child.getCursor(index);
      }
      index -= child.length;
    } else {
      if (index === 0) {
        if (childIndex + 1 < children.length) {
          const next = children.get(childIndex + 1);
          if (next instanceof LoroText) {
            return next.getCursor(0);
          }
        }
        return children.getCursor(childIndex);
      }
      index -= 1;
    }
  }

  const lastChild = children.get(children.length - 1);
  if (lastChild instanceof LoroText) {
    return lastChild.getCursor(lastChild.length);
  }
  return children.getCursor(children.length);
}

export function cursorToAbsolutePosition(
  cursor: Cursor,
  doc: LoroDocType,
  mapping: LoroNodeMapping,
): [number | null, Cursor | undefined] {
  const containerId = cursor.containerId();
  let index = -1;
  let targetChildId: ContainerID;
  let loroNode: LoroNode | undefined;
  let update: Cursor | undefined;

  if (containerId.endsWith("List")) {
    let posResult: { offset: number; update?: Cursor } | undefined;
    try {
      posResult = doc.getCursorPos(cursor);
    } catch {
      return [null, undefined];
    }
    if (!posResult) {
      return [null, undefined];
    }
    const loroList = doc.getContainerById(containerId);
    if (!(loroList instanceof LoroList)) {
      return [null, undefined];
    }

    const parentNode = loroList.parent();
    if (!(parentNode instanceof LoroMap)) {
      return [null, undefined];
    }

    update = posResult.update;
    const listItems = loroList.toArray();
    const limit = Math.min(posResult.offset, listItems.length);
    let childSum = 0;
    for (let i = 0; i < limit; i += 1) {
      const item = listItems[i];
      if (item == null || typeof item !== "object" || !("id" in item)) {
        continue;
      }
      const mapped = mapping.get((item as Container).id);
      if (Array.isArray(mapped)) {
        for (const textNode of mapped) {
          childSum += textNode.nodeSize;
        }
      } else if (mapped != null) {
        childSum += mapped.nodeSize;
      } else {
        return [null, undefined];
      }
    }

    targetChildId = parentNode.id;
    const grandParent = parentNode.parent()?.parent();
    loroNode = grandParent instanceof LoroMap ? (grandParent as LoroNode) : undefined;
    index = childSum;
  } else {
    let posResult: { offset: number; update?: Cursor } | undefined;
    try {
      posResult = doc.getCursorPos(cursor);
    } catch {
      return [null, undefined];
    }
    if (!posResult) {
      return [null, undefined];
    }
    const loroText = doc.getContainerById(containerId);
    if (!(loroText instanceof LoroText)) {
      return [null, undefined];
    }
    update = posResult.update;
    index += posResult.offset;
    targetChildId = loroText.id;
    const grandParent = loroText.parent()?.parent();
    loroNode = grandParent instanceof LoroMap ? (grandParent as LoroNode) : undefined;
  }

  while (loroNode != null) {
    const children = loroNode.get(CHILDREN_KEY);
    if (!(children instanceof LoroList)) {
      return [null, undefined];
    }

    let foundChild = false;
    for (const item of children.toArray()) {
      if (item == null || typeof item !== "object" || !("id" in item)) {
        continue;
      }
      const childContainer = item as Container;
      if (childContainer.id === targetChildId) {
        foundChild = true;
        break;
      }

      const mapped = mapping.get(childContainer.id);
      if (Array.isArray(mapped)) {
        for (const textNode of mapped) {
          index += textNode.nodeSize;
        }
      } else if (mapped != null) {
        index += mapped.nodeSize;
      } else {
        return [null, undefined];
      }
    }

    if (!foundChild) {
      return [null, undefined];
    }

    targetChildId = loroNode.id;
    const nextParent = loroNode.parent()?.parent();
    loroNode = nextParent instanceof LoroMap ? (nextParent as LoroNode) : undefined;
    index += 1;
  }

  return [index, update];
}

export interface ResolvedLoroTextRange {
  containerId: ContainerID;
  startUtf16: number;
  endUtf16: number;
  textStartPmPos: number;
}

export function resolvePmRangeToLoroText(
  doc: LoroDocType,
  mapping: LoroNodeMapping,
  pmDoc: Node,
  rawFrom: number,
  rawTo: number,
): ResolvedLoroTextRange | null {
  const docSize = pmDoc.content.size;
  const from = Math.max(0, Math.min(docSize, Math.min(rawFrom, rawTo)));
  const to = Math.max(0, Math.min(docSize, Math.max(rawFrom, rawTo)));

  const $from = pmDoc.resolve(from);
  const $to = pmDoc.resolve(to);
  if (!$from.parent.isTextblock || !$from.sameParent($to)) {
    return null;
  }

  const parentNode = $from.parent;
  const loroId =
    WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(parentNode) ??
    getContainerIdByNode(mapping, parentNode);
  if (!loroId) {
    return null;
  }

  const container = doc.getContainerById(loroId);
  if (!(container instanceof LoroMap)) {
    return null;
  }
  const children = (container as LoroNode).get(CHILDREN_KEY);
  if (!(children instanceof LoroList)) {
    return null;
  }

  const fromOffset = $from.parentOffset;
  const toOffset = $to.parentOffset;
  const blockContentStart = $from.start();

  if (children.length === 0) {
    // Defense-in-depth for empty textblocks lacking an initial LoroText child (e.g., older peers):
    // return the textblock's LoroMap ContainerID so paraph-core can lazily push a LoroText child.
    if (fromOffset === 0 && toOffset === 0) {
      return {
        containerId: loroId,
        startUtf16: 0,
        endUtf16: 0,
        textStartPmPos: blockContentStart,
      };
    }
    return null;
  }

  let childPmOffset = 0;
  for (let childIndex = 0; childIndex < children.length; childIndex += 1) {
    const child = children.get(childIndex);
    if (child instanceof LoroText) {
      const segStart = childPmOffset;
      const segEnd = childPmOffset + child.length;
      if (fromOffset >= segStart && toOffset <= segEnd) {
        return {
          containerId: child.id,
          startUtf16: fromOffset - segStart,
          endUtf16: toOffset - segStart,
          textStartPmPos: blockContentStart + segStart,
        };
      }
      childPmOffset = segEnd;
    } else {
      childPmOffset += 1;
    }
  }

  return null;
}

export function cursorEq(a?: Cursor | null, b?: Cursor | null): boolean {
  if (!a && !b) {
    return true;
  }
  if (!a || !b) {
    return false;
  }

  const aPos = a.pos();
  const bPos = b.pos();
  return (
    aPos?.peer === bPos?.peer &&
    aPos?.counter === bPos?.counter &&
    a.containerId() === b.containerId() &&
    a.side() === b.side()
  );
}
