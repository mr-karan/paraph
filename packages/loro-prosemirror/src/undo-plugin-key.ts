import type { LoroDoc, UndoManager } from "./wasm";
import { PluginKey } from "prosemirror-state";

export const loroUndoPluginKey = new PluginKey<LoroUndoPluginState>(
  "loro-undo",
);

export interface LoroUndoPluginProps {
  doc: LoroDoc;
  undoManager?: UndoManager;
  mergeInterval?: number;
}

export interface LoroUndoPluginState {
  undoManager: UndoManager;
  recordNewCheckpoint: () => void;
  canUndo: boolean;
  canRedo: boolean;
}
