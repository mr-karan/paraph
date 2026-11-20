import { Cursor, EphemeralStore } from "loro-crdt";
import { PluginKey } from "prosemirror-state";

import {
  createCursorPlugin,
  type CursorPluginOptions,
  type CursorPresenceState,
  type CursorPresenceStore,
  type CursorUser,
  type DocRole,
  type EditorInteractionMode,
} from "./common";

export type ParaphPresencePayload = {
  user: CursorUser;
  role: DocRole;
  mode: EditorInteractionMode;
  cursor: {
    anchor: Uint8Array | null;
    focus: Uint8Array | null;
  };
  activeThreadId: string | null;
};

type PresenceStateMap = Record<string, ParaphPresencePayload>;

function decodeCursorSafe(bytes: unknown): Cursor | undefined {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
    return undefined;
  }
  try {
    return Cursor.decode(bytes);
  } catch {
    return undefined;
  }
}

export class CursorEphemeralStore extends EphemeralStore<PresenceStateMap> {
  private localKey: string;
  private user: CursorUser;
  private role: DocRole;
  private mode: EditorInteractionMode;
  private activeThreadId: string | null = null;
  private lastAnchorBytes: Uint8Array | null = null;
  private lastFocusBytes: Uint8Array | null = null;

  constructor(
    initialLocalKey: string,
    user: CursorUser,
    role: DocRole = "edit",
    mode: EditorInteractionMode = "editing",
    timeout = 30_000,
  ) {
    super(timeout);
    this.localKey = initialLocalKey;
    this.user = user;
    this.role = role;
    this.mode = mode;
    this.publishLocal();
  }

  getLocalKey(): string {
    return this.localKey;
  }

  setLocalKey(nextKey: string): void {
    if (!nextKey || nextKey === this.localKey) {
      this.publishLocal();
      return;
    }
    const previousKey = this.localKey;
    this.localKey = nextKey;
    this.delete(previousKey);
    this.publishLocal();
  }

  setIdentity(
    user: CursorUser,
    role: DocRole,
    mode: EditorInteractionMode,
  ): void {
    this.user = user;
    this.role = role;
    this.mode = mode;
    this.publishLocal();
  }

  setLocalIdentityAndKey(
    nextKey: string,
    user: CursorUser,
    role: DocRole,
    mode: EditorInteractionMode,
  ): void {
    const previousKey = this.localKey;
    const keyChanged = Boolean(nextKey) && nextKey !== previousKey;
    this.user = user;
    this.role = role;
    this.mode = mode;
    if (keyChanged) {
      this.localKey = nextKey;
      this.delete(previousKey);
    }
    this.publishLocal();
  }

  setMode(mode: EditorInteractionMode): void {
    this.mode = mode;
    this.publishLocal();
  }

  setActiveThreadId(threadId: string | null): void {
    this.activeThreadId = threadId;
    this.publishLocal();
  }

  setLocalCursor(anchor?: Cursor, focus?: Cursor): void {
    this.lastAnchorBytes = anchor ? anchor.encode() : null;
    this.lastFocusBytes = focus ? focus.encode() : null;
    this.publishLocal();
  }

  encodeLocal(): Uint8Array {
    return this.encode(this.localKey);
  }

  private publishLocal(): void {
    this.set(this.localKey, {
      user: this.user,
      role: this.role,
      mode: this.mode,
      cursor: {
        anchor: this.lastAnchorBytes,
        focus: this.lastFocusBytes,
      },
      activeThreadId: this.activeThreadId,
    });
  }

  getLocal(): CursorPresenceState | undefined {
    const raw = this.get(this.localKey);
    if (!raw) {
      return undefined;
    }
    return this.decodePayload(raw);
  }

  getAll(): Record<string, CursorPresenceState> {
    const out: Record<string, CursorPresenceState> = {};
    for (const [key, raw] of Object.entries(this.getAllStates())) {
      if (!raw || typeof raw !== "object") {
        continue;
      }
      const decoded = this.decodePayload(raw);
      if (decoded) {
        out[key] = decoded;
      }
    }
    return out;
  }

  private decodePayload(
    raw: ParaphPresencePayload,
  ): CursorPresenceState | undefined {
    if (!raw.user || typeof raw.user.name !== "string") {
      return undefined;
    }
    return {
      user: {
        id: typeof raw.user.id === "string" ? raw.user.id : "anon",
        name: raw.user.name,
        colorIndex:
          typeof raw.user.colorIndex === "number" ? raw.user.colorIndex : 0,
        avatarUrl:
          typeof raw.user.avatarUrl === "string" ? raw.user.avatarUrl : null,
      },
      role: raw.role ?? "edit",
      mode: raw.mode ?? "editing",
      activeThreadId:
        typeof raw.activeThreadId === "string" ? raw.activeThreadId : null,
      anchor: decodeCursorSafe(raw.cursor?.anchor),
      focus: decodeCursorSafe(raw.cursor?.focus),
    };
  }

  subscribeBy(
    listener: (by: "local" | "import" | "timeout") => void,
  ): () => void {
    return super.subscribe((event) => listener(event.by));
  }
}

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
  getAll: () => store.getAll(),
  getLocal: () => store.getLocal(),
  setLocalCursor: (anchor, focus) => store.setLocalCursor(anchor, focus),
  subscribe: (listener) => store.subscribeBy(listener),
});
