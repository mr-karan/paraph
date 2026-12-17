import { type Cursor, type LoroEventBatch, LoroList, LoroMap, LoroText, type ContainerID } from "./wasm";
import { Fragment, Slice, type Node } from "prosemirror-model";
import { type EditorState, Plugin, TextSelection, type Transaction } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import {
  convertPmSelectionToCursors,
  cursorToAbsolutePosition,
} from "./cursor/common";
import {
  CHILDREN_KEY,
  clearChangedNodes,
  createNodeFromLoroObj,
  type LoroNode,
  type LoroNodeMapping,
  type TextBlockChange,
  ROOT_DOC_KEY,
  safeSetSelection,
  updateLoroToPmState,
  WEAK_NODE_TO_LORO_CONTAINER_MAPPING,
} from "./lib";
import {
  loroSyncPluginKey,
  type LoroSyncPluginProps,
  type LoroSyncPluginState,
  type MountedText,
} from "./sync-plugin-key";
import { configLoroTextStyle } from "./text-style";

type PluginTransactionType =
  | { type: "doc-changed"; transactions: readonly Transaction[] }
  | { type: "non-local-updates"; changedBy: "local" | "import" | "checkout"; undoRestoredText: boolean }
  | { type: "update-state"; state: Partial<LoroSyncPluginState> };

function getRootLoroMap(state: LoroSyncPluginState): LoroNode {
  if (state.containerId) {
    const found = state.doc.getContainerById(state.containerId);
    if (found instanceof LoroMap) {
      return found;
    }
    throw new Error(`Container ${state.containerId} is not a LoroMap`);
  }
  return state.doc.getMap(ROOT_DOC_KEY);
}

function mountedTextblocks(
  doc: Node, sync: LoroSyncPluginState, change: TextBlockChange | null,
): Map<ContainerID, MountedText> {
  const offsets = new Map<ContainerID, MountedText>();
  // Comment selection depends on document order. Keep the prefix, remount the
  // edited block (including inline atoms), then shift the untouched suffix.
  if (change) {
    for (const [id, part] of sync.textblocks) {
      if (part.from >= change.from) break;
      offsets.set(id, part);
    }
  }
  doc.nodesBetween(change?.from ?? 0, change?.newEnd ?? doc.content.size, (node, pos) => {
    if (!node.isTextblock) return true;
    const id = WEAK_NODE_TO_LORO_CONTAINER_MAPPING.get(node);
    const block = id && sync.doc.getContainerById(id);
    const children = block instanceof LoroMap ? block.get(CHILDREN_KEY) : null;
    if (!(children instanceof LoroList)) return false;
    let from = pos + 1;
    for (let i = 0; i < children.length; i += 1) {
      const child = children.get(i);
      if (child instanceof LoroText) {
        const to = from + child.length;
        offsets.set(child.id, { from, to, text: child });
        from = to;
      } else if (child instanceof LoroMap) {
        const mapped = sync.mapping.get(child.id);
        if (mapped && !Array.isArray(mapped)) from += mapped.nodeSize;
      }
    }
    return false;
  });
  if (change) {
    const delta = change.newEnd - change.oldEnd;
    for (const [id, part] of sync.textblocks) {
      if (part.from < change.oldEnd) continue;
      offsets.set(id, delta === 0 ? part : {
        text: part.text, from: part.from + delta, to: part.to + delta,
      });
    }
  }
  return offsets;
}

export const LoroSyncPlugin = (
  props: LoroSyncPluginProps,
): Plugin<LoroSyncPluginState> => {
  return new Plugin<LoroSyncPluginState>({
    key: loroSyncPluginKey,
    props: {
      editable: (state) => {
        const syncState = loroSyncPluginKey.getState(state);
        if (
          !syncState ||
          syncState.snapshot != null ||
          syncState.docSubscription === undefined
        ) {
          return false;
        }
        return getRootLoroMap(syncState).size > 0;
      },
    },
    state: {
      init: (_config, editorState): LoroSyncPluginState => {
        configLoroTextStyle(props.doc, editorState.schema);
        return {
          doc: props.doc,
          mapping: props.mapping ?? new Map(),
          changedBy: "local",
          textblocks: new Map(),
          undoRestoredText: false,
          containerId: props.containerId,
        };
      },
      apply: (tr, pluginState, _oldEditorState, newEditorState) => {
        const meta = tr.getMeta(loroSyncPluginKey) as
          | PluginTransactionType
          | undefined;

        let nextState: LoroSyncPluginState = {
          ...pluginState,
          undoRestoredText: meta?.type === "non-local-updates" && meta.undoRestoredText,
          changedBy:
            meta?.type === "non-local-updates" ? meta.changedBy : "local",
        };

        let change: TextBlockChange | null = null;
        switch (meta?.type) {
          case "doc-changed":
            change = updateLoroToPmState(
              nextState.doc,
              nextState.mapping,
              newEditorState,
              props.containerId,
              meta.transactions,
            );
            break;
          case "update-state":
            nextState = { ...nextState, ...meta.state };
            break;
          default:
            break;
        }
        // Local edits are synchronized by the appended transaction.
        if (meta?.type === "doc-changed" || (meta && tr.docChanged)) {
          nextState.textblocks = mountedTextblocks(tr.doc, nextState, change);
        }
        return nextState;
      },
    },
    appendTransaction: (transactions, _oldEditorState, newEditorState) => {
      const localChanges = transactions.filter((tr) => {
        if (!tr.docChanged) {
          return false;
        }
        const meta = tr.getMeta(loroSyncPluginKey) as
          | PluginTransactionType
          | undefined;
        return (
          meta?.type !== "non-local-updates" && meta?.type !== "update-state"
        );
      });
      if (localChanges.length) {
        return newEditorState.tr.setMeta(loroSyncPluginKey, {
          type: "doc-changed",
          transactions: localChanges,
        } satisfies PluginTransactionType);
      }
      return null;
    },
    view: (view: EditorView) => {
      let destroyed = false;
      let subscriptionCleanup: (() => void) | undefined;
      const timeoutId = setTimeout(() => {
        if (destroyed || view.isDestroyed) {
          return;
        }
        subscriptionCleanup = initSyncView(view);
      }, 0);
      return {
        update: (_view: EditorView, _prevState: EditorState) => {},
        destroy: () => {
          destroyed = true;
          clearTimeout(timeoutId);
          subscriptionCleanup?.();
        },
      };
    },
  });
};

function initSyncView(view: EditorView): (() => void) | undefined {
  const state = loroSyncPluginKey.getState(view.state);
  if (!state) {
    return undefined;
  }

  state.docSubscription?.unsubscribe();

  const innerDoc = getRootLoroMap(state);
  const onChange = (event: LoroEventBatch) => updateNodeOnLoroEvent(view, event);
  const docSubscription = state.doc.subscribe(onChange, state.containerId);
  const mapping: LoroNodeMapping = new Map();

  if (innerDoc.size === 0) {
    const tr = view.state.tr.setMeta(loroSyncPluginKey, {
      type: "update-state",
      state: { mapping, docSubscription: docSubscription ?? null, snapshot: null },
    } satisfies PluginTransactionType);
    view.dispatch(tr);
  } else {
    const node = createNodeFromLoroObj(view.state.schema, innerDoc, mapping);
    if (node != null) {
      const tr = view.state.tr.replace(
        0,
        view.state.doc.content.size,
        new Slice(Fragment.from(node.content), 0, 0),
      );
      tr.setMeta(loroSyncPluginKey, {
        type: "update-state",
        state: {
          mapping,
          docSubscription: docSubscription ?? null,
          snapshot: null,
        },
      } satisfies PluginTransactionType);
      view.dispatch(tr);
    }
  }

  return () => {
    docSubscription?.unsubscribe();
  };
}

function updateNodeOnLoroEvent(view: EditorView, event: LoroEventBatch): void {
  if (view.isDestroyed) {
    return;
  }

  const state = loroSyncPluginKey.getState(view.state);
  if (!state) {
    return;
  }
  if (
    event.by === "local" &&
    (event.origin === "loroSyncPlugin" || event.origin === "sys:init")
  ) {
    return;
  }

  const mapping = state.mapping;
  clearChangedNodes(state.doc, event, mapping, state.containerId);
  const innerDoc = getRootLoroMap(state);
  if (innerDoc.size === 0) {
    return;
  }

  const { anchor, focus } = convertPmSelectionToCursors(
    view.state.doc,
    view.state.selection,
    state,
  );

  const node = createNodeFromLoroObj(view.state.schema, innerDoc, mapping);
  if (node == null) {
    return;
  }

  const tr = view.state.tr.replace(
    0,
    view.state.doc.content.size,
    new Slice(Fragment.from(node.content), 0, 0),
  );
  if (anchor != null) {
    const [anchorPos] = cursorToAbsolutePosition(anchor, state.doc, mapping);
    const [focusPos] = focus
      ? cursorToAbsolutePosition(focus, state.doc, mapping)
      : [undefined];
    if (anchorPos != null) {
      const docSize = tr.doc.content.size;
      const clampedAnchor = Math.max(0, Math.min(docSize, anchorPos));
      const clampedHead =
        focusPos != null
          ? Math.max(0, Math.min(docSize, focusPos))
          : clampedAnchor;
      tr.setSelection(
        TextSelection.between(
          tr.doc.resolve(clampedAnchor),
          tr.doc.resolve(clampedHead),
        ),
      );
    }
  }
  tr.setMeta(loroSyncPluginKey, {
    type: "non-local-updates",
    changedBy: event.by,
    undoRestoredText: event.by === "local" && event.origin === "undo",
  } satisfies PluginTransactionType);
  view.dispatch(tr);
}

export function syncCursorsToPmSelection(
  view: EditorView,
  anchor: Cursor,
  focus?: Cursor,
): void {
  if (view.isDestroyed) {
    return;
  }

  const state = loroSyncPluginKey.getState(view.state);
  if (!state) {
    return;
  }

  const { doc, mapping } = state;
  const [anchorPos] = cursorToAbsolutePosition(anchor, doc, mapping);
  const [focusPos] = focus
    ? cursorToAbsolutePosition(focus, doc, mapping)
    : [undefined];
  if (anchorPos == null) {
    return;
  }

  safeSetSelection(view, anchorPos, focusPos ?? undefined);
}
