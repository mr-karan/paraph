import type { Cursor } from "loro-crdt";
import { UndoManager } from "loro-crdt";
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
  const undoManager =
    props.undoManager ??
    new UndoManager(props.doc, {
      mergeInterval: 500,
      excludeOriginPrefixes: ["remote:", "sys:"],
    });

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
      undoManager.setOnPush((isUndo) => {
        const loroState = loroSyncPluginKey.getState(view.state);
        if (loroState?.doc == null) {
          return { value: null, cursors: [] };
        }

        const cursors: Cursor[] = [];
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
          cursors.push(selection.anchor);
        }
        if (selection.focus) {
          cursors.push(selection.focus);
        }

        return { value: null, cursors };
      });

      undoManager.setOnPop((_isUndo, meta) => {
        const loroState = loroSyncPluginKey.getState(view.state);
        if (loroState?.doc == null) {
          return;
        }

        const anchor = meta.cursors[0];
        const focus = meta.cursors[1];
        if (anchor == null) {
          return;
        }
        setTimeout(() => {
          syncCursorsToPmSelection(view, anchor, focus);
        }, 0);
      });

      return {
        destroy: () => {
          undoManager.setOnPop();
          undoManager.setOnPush();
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
