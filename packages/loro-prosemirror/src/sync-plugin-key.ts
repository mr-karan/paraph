import type { ContainerID, LoroDoc, LoroText, Subscription } from "./wasm";
import { PluginKey } from "prosemirror-state";
import type { EditorView } from "prosemirror-view";
import type { LoroDocType, LoroNodeMapping } from "./lib";

export const loroSyncPluginKey = new PluginKey<LoroSyncPluginState>(
  "loro-sync",
);

export interface LoroSyncPluginProps {
  doc: LoroDocType;
  mapping?: LoroNodeMapping;
  containerId?: ContainerID;
}

export interface MountedText {
  from: number;
  to: number;
  text: LoroText;
}

export interface LoroSyncPluginState extends LoroSyncPluginProps {
  textblocks: ReadonlyMap<ContainerID, MountedText>;
  undoRestoredText: boolean;
  changedBy: "local" | "import" | "checkout";
  mapping: LoroNodeMapping;
  snapshot?: LoroDoc | null;
  view?: EditorView;
  containerId?: ContainerID;
  docSubscription?: Subscription | null;
}
