import { PluginKey } from "prosemirror-state";
import { createCursorPlugin, type CursorPluginOptions, type CursorPresenceStore } from "./common";
import type { CursorEphemeralStore } from "./ephemeral-store";

export const loroEphemeralCursorPluginKey = new PluginKey<{
  presenceUpdated: boolean;
}>("loro-ephemeral-cursor");

export const LoroEphemeralCursorPlugin = (
  store: CursorEphemeralStore,
  options: CursorPluginOptions = {},
) =>
  createCursorPlugin(
    loroEphemeralCursorPluginKey,
    ephemeralStoreAdapter(store),
    options,
  );

const ephemeralStoreAdapter = (
  store: CursorEphemeralStore,
): CursorPresenceStore => ({
  getLocalKey: () => store.getLocalKey(),
  getAll: () => store.visibleCursors(),
  getLocal: () => store.getLocal(),
  setLocalCursor: (anchor, focus) => store.setLocalCursor(anchor, focus),
  subscribe: (listener) => store.subscribeBy(listener),
});
