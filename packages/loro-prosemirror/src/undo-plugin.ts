import type { Cursor } from "./wasm";
import { UndoManager } from "./wasm";
import { type Command, EditorState, Plugin } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import { convertPmSelectionToCursors } from "./cursor/common";
import { syncCursorsToPmSelection } from "./sync-plugin";
import { loroSyncPluginKey } from "./sync-plugin-key";
import { configLoroTextStyle } from "./text-style";
import {
  loroUndoPluginKey,
  type LoroUndoPluginProps,
  type LoroUndoPluginState,
} from "./undo-plugin-key";

type SelectionCursors = { anchor: Cursor | null; focus: Cursor | null };

export const LoroUndoPlugin = (
  props: LoroUndoPluginProps,
): Plugin<LoroUndoPluginState> => {
  const mergeInterval = props.mergeInterval ?? 500;
  const undoManager = props.undoManager ?? new UndoManager(props.doc, mergeInterval);
  let isolated = false;

  let lastSelection: SelectionCursors = {
    anchor: null,
    focus: null,
  };

  return new Plugin<LoroUndoPluginState>({
    key: loroUndoPluginKey,
    state: {
      init: (_config, editorState): LoroUndoPluginState => {
        configLoroTextStyle(props.doc, editorState.schema);
        undoManager.addExcludeOriginPrefix("remote:");
        undoManager.addExcludeOriginPrefix("sys:");
        return {
          undoManager,
          recordNewCheckpoint() {
            undoManager.recordNewCheckpoint();
            // Loro 1.18 records pending edits at a checkpoint without closing its merge window.
            undoManager.setMergeInterval(0);
            isolated = true;
          },
          canUndo: undoManager.canUndo(),
          canRedo: undoManager.canRedo(),
        };
      },
      apply: (_tr, pluginState, oldEditorState) => {
        const loroState = loroSyncPluginKey.getState(oldEditorState);
        if (!loroState) {
          return pluginState;
        }

        const { anchor, focus } = convertPmSelectionToCursors(
          oldEditorState.doc,
          oldEditorState.selection,
          loroState,
        );
        lastSelection = {
          anchor: anchor ?? null,
          focus: focus ?? null,
        };

        return {
          ...pluginState,
          canUndo: undoManager.canUndo(),
          canRedo: undoManager.canRedo(),
        };
      },
    },
    view: (view: EditorView) => {
      const subscription = props.doc.subscribe((event) => {
        if (isolated && event.by === "local" && event.origin === "loroSyncPlugin") {
          undoManager.setMergeInterval(mergeInterval);
          isolated = false;
        }
      });
      undoManager.setOnPush((isUndo) => {
        const loroState = loroSyncPluginKey.getState(view.state);
        if (loroState?.doc == null) {
          return [];
        }

        const cursors: Uint8Array[] = [];
        let selection: SelectionCursors = { ...lastSelection };
        if (!isUndo) {
          const current = convertPmSelectionToCursors(
            view.state.doc,
            view.state.selection,
            loroState,
          );
          selection = {
            anchor: current.anchor ?? null,
            focus: current.focus ?? null,
          };
        }

        if (selection.anchor) {
          cursors.push(selection.anchor.encode());
        }
        if (selection.focus) {
          cursors.push(selection.focus.encode());
        }

        return cursors;
      });

      undoManager.setOnPop((cursors) => {
        const loroState = loroSyncPluginKey.getState(view.state);
        if (loroState?.doc == null) {
          return;
        }

        const anchor = cursors[0];
        const focus = cursors[1];
        if (anchor == null) {
          return;
        }
        setTimeout(() => {
          syncCursorsToPmSelection(view, anchor, focus);
        }, 0);
      });

      return {
        destroy: () => {
          subscription.unsubscribe();
          undoManager.setOnPop();
          undoManager.setOnPush();
          if (!props.undoManager) {
            undoManager.free();
          }
        },
      };
    },
  });
};

export function canUndo(state: EditorState): boolean {
  const undoState = loroUndoPluginKey.getState(state);
  return undoState?.undoManager.canUndo() ?? false;
}

export function canRedo(state: EditorState): boolean {
  const undoState = loroUndoPluginKey.getState(state);
  return undoState?.undoManager.canRedo() ?? false;
}

function isEditorEditable(state: EditorState, view?: EditorView): boolean {
  if (view) {
    return view.editable;
  }
  const syncState = loroSyncPluginKey.getState(state);
  if (!syncState || syncState.snapshot != null) {
    return false;
  }
  return syncState.doc.getMap("doc").size > 0;
}

export const undo: Command = (state, dispatch, view): boolean => {
  if (!isEditorEditable(state, view)) {
    return false;
  }
  const undoState = loroUndoPluginKey.getState(state);
  if (!undoState) {
    return false;
  }
  if (!dispatch) {
    return undoState.undoManager.canUndo();
  }
  return undoState.undoManager.undo();
};

export const redo: Command = (state, dispatch, view): boolean => {
  if (!isEditorEditable(state, view)) {
    return false;
  }
  const undoState = loroUndoPluginKey.getState(state);
  if (!undoState) {
    return false;
  }
  if (!dispatch) {
    return undoState.undoManager.canRedo();
  }
  return undoState.undoManager.redo();
};
