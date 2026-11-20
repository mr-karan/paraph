import { type Cursor, type LoroEventBatch, LoroMap } from "loro-crdt";
import { Fragment, Slice } from "prosemirror-model";
import { type EditorState, Plugin, TextSelection } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import {
  convertPmSelectionToCursors,
  cursorToAbsolutePosition,
} from "./cursor/common";
import {
  clearChangedNodes,
  createNodeFromLoroObj,
  type LoroNode,
  type LoroNodeMapping,
  ROOT_DOC_KEY,
  safeSetSelection,
  updateLoroToPmState,
} from "./lib";
import {
  loroSyncPluginKey,
  type LoroSyncPluginProps,
  type LoroSyncPluginState,
} from "./sync-plugin-key";
import { configLoroTextStyle } from "./text-style";

type PluginTransactionType =
  | { type: "doc-changed" }
  | { type: "non-local-updates"; changedBy: "local" | "import" | "checkout" }
  | { type: "update-state"; state: Partial<LoroSyncPluginState> };

function getRootLoroMap(state: LoroSyncPluginState): LoroNode {
  if (state.containerId) {
    const found = state.doc.getContainerById(state.containerId);
    if (found instanceof LoroMap) {
      return found as LoroNode;
    }
    throw new Error(`Container ${state.containerId} is not a LoroMap`);
  }
  return state.doc.getMap(ROOT_DOC_KEY);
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
          containerId: props.containerId,
        };
      },
      apply: (tr, pluginState, _oldEditorState, newEditorState) => {
        const meta = tr.getMeta(loroSyncPluginKey) as
          | PluginTransactionType
          | undefined;

        let nextState: LoroSyncPluginState = {
          ...pluginState,
          changedBy:
            meta?.type === "non-local-updates" ? meta.changedBy : "local",
        };

        switch (meta?.type) {
          case "doc-changed":
            updateLoroToPmState(
              nextState.doc,
              nextState.mapping,
              newEditorState,
              props.containerId,
            );
            break;
          case "update-state":
            nextState = { ...nextState, ...meta.state };
            break;
          default:
            break;
        }
        return nextState;
      },
    },
    appendTransaction: (transactions, _oldEditorState, newEditorState) => {
      const hasLocalDocMutation = transactions.some((tr) => {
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
      if (hasLocalDocMutation) {
        return newEditorState.tr.setMeta(loroSyncPluginKey, {
          type: "doc-changed",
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

  state.docSubscription?.();

  const docSubscription = state.containerId
    ? state.doc.getContainerById(state.containerId)?.subscribe((event) => {
        updateNodeOnLoroEvent(view, event);
      })
    : state.doc.subscribe((event) => {
        updateNodeOnLoroEvent(view, event);
      });

  const innerDoc = getRootLoroMap(state);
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
    docSubscription?.();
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
