import { Cursor, EphemeralStore, type Value } from "../wasm";
import type { CursorPresenceState, CursorUser, DocRole, EditorInteractionMode } from "./common";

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

function isValueMap(value: Value | undefined): value is Record<string, Value> {
  return value != null && typeof value === "object" &&
    !Array.isArray(value) && !(value instanceof Uint8Array);
}

function decodeRole(value: Value | undefined): DocRole {
  switch (value) {
    case "view":
    case "comment":
    case "suggest":
    case "owner":
      return value;
    default:
      return "edit";
  }
}

export class CursorEphemeralStore extends EphemeralStore {
  private readonly recent = new Map<string, CursorPresenceState>();
  private readonly stopTracking: () => void;
  private readonly localRefresh: ReturnType<typeof setInterval>;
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
    // Decode only changed records. Cursor decorations are rebuilt on every remote edit.
    this.stopTracking = this.subscribe(({ changed }) => {
      for (const key of changed) {
        this.recent.delete(key);
        const value = this.get(key);
        const state = value && this.decodePayload(value);
        if (state) this.recent.set(key, state);
      }
    });
    this.localKey = initialLocalKey;
    this.user = user;
    this.role = role;
    this.mode = mode;
    this.publishLocal();
    // The local record expires like any other, which would drop the user
    // from their own presence list after `timeout` ms of idling.
    this.localRefresh = setInterval(() => this.publishLocal(), Math.max(1_000, timeout / 3));
    (this.localRefresh as { unref?: () => void }).unref?.();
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
      user: { ...this.user },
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

  override destroy(): void {
    clearInterval(this.localRefresh);
    this.stopTracking();
    this.recent.clear();
    super.destroy();
  }

  getAll(): Record<string, CursorPresenceState> {
    return Object.fromEntries(this.recent);
  }

  visibleCursors(): Record<string, CursorPresenceState> {
    return Object.fromEntries([...this.recent].filter(([key, state]) =>
      key !== this.localKey && state.focus && state.mode !== "viewing",
    ).slice(-12));
  }

  private decodePayload(
    raw: Value,
  ): CursorPresenceState | undefined {
    if (!isValueMap(raw)) {
      return undefined;
    }
    const { user, role, mode, cursor, activeThreadId } = raw;
    if (!isValueMap(user) || typeof user.name !== "string") {
      return undefined;
    }
    return {
      user: {
        id: typeof user.id === "string" ? user.id : "anon",
        name: user.name,
        colorIndex: typeof user.colorIndex === "number" ? user.colorIndex : 0,
        avatarUrl: typeof user.avatarUrl === "string" ? user.avatarUrl : null,
      },
      role: decodeRole(role),
      mode: mode === "suggesting" || mode === "viewing" ? mode : "editing",
      activeThreadId: typeof activeThreadId === "string" ? activeThreadId : null,
      anchor: isValueMap(cursor) ? decodeCursorSafe(cursor.anchor) : undefined,
      focus: isValueMap(cursor) ? decodeCursorSafe(cursor.focus) : undefined,
    };
  }

  subscribeBy(
    listener: (by: "local" | "import" | "timeout") => void,
  ): () => void {
    return super.subscribe((event) => listener(event.by));
  }
}
