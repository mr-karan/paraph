import { LoroDoc, VersionVector } from "loro-crdt";
import {
  CursorEphemeralStore,
  type CursorUser,
  type DocRole,
  type EditorInteractionMode,
  type LoroDocType,
} from "loro-prosemirror";
import {
  clampModeForRole,
  type ConnectionStatus,
  type PeerPresenceItem,
  type WasmDocSummary,
} from "../stores/session";
import {
  createWasmSuggestBridge,
  ensureParaphCoreWasm,
  inspectLoroSnapshotViaWasm,
  type ParaphSuggestBridge,
  type WasmSuggestFormatMarkType,
  type WasmSuggestFormatOp,
  type WasmSuggestOpResult,
  type WasmVerifiedActor,
} from "../wasm/bridge";

const MSG_SYNC = 0x00;
const MSG_EPHEMERAL = 0x01;
const MSG_AUTH_STATUS = 0x02;
const MSG_DOC_EVENT = 0x03;

const SYNC_STEP_1 = 0x00;
const SYNC_STEP_2 = 0x01;
const SYNC_UPDATE = 0x02;
const SYNC_FULL_RESET = 0x03;

const IDB_NAME = "paraph_offline_v1";
const IDB_STORE = "doc_snapshots";
const IDB_DEBOUNCE_MS = 500;
const WS_CLOSE_DOC_TRASHED = 4410;

export interface HealthInfo {
  status: string;
  version: string;
  db: "sqlite" | "postgres";
}

export type DocStatusFilter =
  | "all"
  | "draft"
  | "in_review"
  | "approved"
  | "approved_outdated"
  | "changes_requested"
  | "trash";

export interface DocRecord {
  id: string;
  slug: string;
  title: string;
  tags: string[];
  reviewStatus: string;
  restoreEpoch: number;
  openSuggestionsCount: number;
  openCommentsCount: number;
  excerpt: string;
  ownerName: string;
  ownerColorIndex: number;
  createdAt: string;
  updatedAt: string;
  trashedAt: string | null;
}

export interface DocListPage {
  items: DocRecord[];
  total: number;
  availableTags: string[];
}

export type DocEventMessage =
  | { type: "doc.updated"; data: DocRecord }
  | { type: "doc.trashed"; data: { id: string } };

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiClientError";
    this.status = status;
    this.code = code;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function expectString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string {
  const val = rec[field];
  if (typeof val !== "string") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected string for '${field}'`,
    );
  }
  return val;
}

function expectNumber(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): number {
  const val = rec[field];
  if (typeof val !== "number" || !Number.isFinite(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected finite number for '${field}'`,
    );
  }
  return val;
}

function expectNullableString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string | null {
  const val = rec[field];
  if (val === null) {
    return null;
  }
  if (typeof val !== "string") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected string or null for '${field}'`,
    );
  }
  return val;
}

function expectStringArray(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string[] {
  const val = rec[field];
  if (!Array.isArray(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected array for '${field}'`,
    );
  }
  const out: string[] = [];
  for (const item of val) {
    if (typeof item !== "string") {
      throw new ApiClientError(
        502,
        "INVALID_RESPONSE",
        `Invalid ${context}: expected string items in '${field}'`,
      );
    }
    out.push(item);
  }
  return out;
}

export function parseApiError(raw: unknown, status: number): ApiClientError {
  if (isRecord(raw) && isRecord(raw["error"])) {
    const errObj = raw["error"];
    const code =
      typeof errObj["code"] === "string" && errObj["code"].length > 0
        ? errObj["code"]
        : `HTTP_${status}`;
    const message =
      typeof errObj["message"] === "string" && errObj["message"].length > 0
        ? errObj["message"]
        : `Request failed with status ${status}`;
    return new ApiClientError(status, code, message);
  }
  return new ApiClientError(
    status,
    `HTTP_${status}`,
    `Request failed with status ${status}`,
  );
}

export function parseHealthInfo(raw: unknown): HealthInfo {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid health response: expected object",
    );
  }
  const status = expectString(raw, "status", "health response");
  const version = expectString(raw, "version", "health response");
  const dbRaw = expectString(raw, "db", "health response");
  if (dbRaw !== "sqlite" && dbRaw !== "postgres") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid health response: unsupported db backend '${dbRaw}'`,
    );
  }
  return { status, version, db: dbRaw };
}

export function parseDocRecord(raw: unknown): DocRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document response: expected object",
    );
  }
  return {
    id: expectString(raw, "id", "document"),
    slug: expectString(raw, "slug", "document"),
    title: expectString(raw, "title", "document"),
    tags: expectStringArray(raw, "tags", "document"),
    reviewStatus: expectString(raw, "reviewStatus", "document"),
    restoreEpoch: expectNumber(raw, "restoreEpoch", "document"),
    openSuggestionsCount: expectNumber(raw, "openSuggestionsCount", "document"),
    openCommentsCount: expectNumber(raw, "openCommentsCount", "document"),
    excerpt: expectString(raw, "excerpt", "document"),
    ownerName: expectString(raw, "ownerName", "document"),
    ownerColorIndex: expectNumber(raw, "ownerColorIndex", "document"),
    createdAt: expectString(raw, "createdAt", "document"),
    updatedAt: expectString(raw, "updatedAt", "document"),
    trashedAt: expectNullableString(raw, "trashedAt", "document"),
  };
}

export function parseDocListPage(raw: unknown): DocListPage {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document list response: expected object",
    );
  }
  const itemsRaw = raw["items"];
  if (!Array.isArray(itemsRaw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document list response: expected array for 'items'",
    );
  }
  const items = itemsRaw.map((entry) => parseDocRecord(entry));
  const total = expectNumber(raw, "total", "document list");
  const availableTags = expectStringArray(
    raw,
    "availableTags",
    "document list",
  );
  return { items, total, availableTags };
}

function parseDocEventMessage(raw: unknown): DocEventMessage | null {
  if (!isRecord(raw)) {
    return null;
  }
  const type = raw["type"];
  if (type === "doc.updated") {
    try {
      return { type: "doc.updated", data: parseDocRecord(raw["data"]) };
    } catch {
      return null;
    }
  }
  if (type === "doc.trashed") {
    const data = raw["data"];
    if (isRecord(data) && typeof data["id"] === "string") {
      return { type: "doc.trashed", data: { id: data["id"] } };
    }
    return null;
  }
  return null;
}

async function requestEnvelope<T>(
  url: string,
  init: RequestInit,
  parseData: (raw: unknown) => T,
): Promise<T> {
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  if (init.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  let response: Response;
  try {
    response = await fetch(url, { ...init, headers });
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    throw new ApiClientError(0, "NETWORK_ERROR", `Network error: ${detail}`);
  }

  let body: unknown = null;
  const contentType = response.headers.get("content-type") ?? "";
  if (contentType.includes("application/json")) {
    try {
      body = await response.json();
    } catch {
      body = null;
    }
  }

  if (!response.ok) {
    throw parseApiError(body, response.status);
  }

  if (!isRecord(body) || !("data" in body)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Server response missing 'data' envelope",
    );
  }

  return parseData(body["data"]);
}

export async function fetchHealth(): Promise<HealthInfo> {
  return requestEnvelope("/api/v1/health", { method: "GET" }, parseHealthInfo);
}

export async function listDocs(params?: {
  q?: string;
  status?: DocStatusFilter;
  tag?: string;
  limit?: number;
  offset?: number;
}): Promise<DocListPage> {
  const search = new URLSearchParams();
  if (params?.q !== undefined && params.q.trim().length > 0) {
    search.set("q", params.q.trim());
  }
  if (params?.status !== undefined && params.status !== "all") {
    search.set("status", params.status);
  }
  if (params?.tag !== undefined && params.tag.trim().length > 0) {
    search.set("tag", params.tag.trim());
  }
  if (params?.limit !== undefined) {
    search.set("limit", String(params.limit));
  }
  if (params?.offset !== undefined && params.offset > 0) {
    search.set("offset", String(params.offset));
  }
  const qs = search.toString();
  const url = qs.length > 0 ? `/api/v1/docs?${qs}` : "/api/v1/docs";
  return requestEnvelope(url, { method: "GET" }, parseDocListPage);
}

export async function createDoc(input?: {
  title?: string;
  tags?: string[];
  slug?: string;
}): Promise<DocRecord> {
  const payload: Record<string, unknown> = {};
  if (input?.title !== undefined) {
    payload["title"] = input.title;
  }
  if (input?.tags !== undefined) {
    payload["tags"] = input.tags;
  }
  if (input?.slug !== undefined) {
    payload["slug"] = input.slug;
  }
  return requestEnvelope(
    "/api/v1/docs",
    { method: "POST", body: JSON.stringify(payload) },
    parseDocRecord,
  );
}

export async function getDoc(idOrSlug: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(idOrSlug)}`,
    { method: "GET" },
    parseDocRecord,
  );
}

export async function updateDocMeta(
  id: string,
  patch: { title?: string; tags?: string[] },
): Promise<DocRecord> {
  const payload: Record<string, unknown> = {};
  if (patch.title !== undefined) {
    payload["title"] = patch.title;
  }
  if (patch.tags !== undefined) {
    payload["tags"] = patch.tags;
  }
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}`,
    { method: "PATCH", body: JSON.stringify(payload) },
    parseDocRecord,
  );
}

export async function trashDoc(id: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}`,
    { method: "DELETE" },
    parseDocRecord,
  );
}

export async function restoreDoc(id: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}/restore`,
    { method: "POST" },
    parseDocRecord,
  );
}

export interface AuthStatusMessage {
  ephemeralKey: string;
  actorKey: string;
  displayName?: string;
  colorIndex?: number;
  role: DocRole;
  canEdit: boolean;
  canSuggest: boolean;
  canComment: boolean;
  snapshotEpoch: number;
  restoreEpoch: number;
  errorCode?: string | null;
  reason?: string | null;
}

export interface CollabClientCallbacks {
  onStatusChange: (status: ConnectionStatus) => void;
  onHydrationChange: (hydrated: boolean) => void;
  onAuthStatus: (msg: AuthStatusMessage) => void;
  onPeersChange: (peers: PeerPresenceItem[]) => void;
  onWasmSummary: (
    valid: boolean,
    summary: WasmDocSummary,
    version: string,
  ) => void;
  onFullReset?: (
    snapshotBytes: Uint8Array,
    snapshotEpoch: number,
    restoreEpoch: number,
  ) => void;
  onDocEvent?: (event: DocEventMessage) => void;
}

export interface ConnectSessionOptions {
  docId: string;
  name: string;
  role: DocRole;
  colorIndex: number;
  mode: EditorInteractionMode;
  initialSnapshot?: Uint8Array;
  initialSnapshotEpoch?: number;
  initialRestoreEpoch?: number;
  callbacks: CollabClientCallbacks;
}

function isDocRole(val: unknown): val is DocRole {
  return (
    val === "view" ||
    val === "comment" ||
    val === "suggest" ||
    val === "edit" ||
    val === "owner"
  );
}

function parseAuthStatusMessage(raw: unknown): AuthStatusMessage | null {
  if (!isRecord(raw)) {
    return null;
  }
  const rec = raw;
  if (
    typeof rec["ephemeralKey"] !== "string" ||
    typeof rec["actorKey"] !== "string" ||
    !isDocRole(rec["role"]) ||
    typeof rec["canEdit"] !== "boolean" ||
    typeof rec["canSuggest"] !== "boolean" ||
    typeof rec["canComment"] !== "boolean" ||
    typeof rec["snapshotEpoch"] !== "number" ||
    typeof rec["restoreEpoch"] !== "number"
  ) {
    return null;
  }
  const msg: AuthStatusMessage = {
    ephemeralKey: rec["ephemeralKey"],
    actorKey: rec["actorKey"],
    role: rec["role"],
    canEdit: rec["canEdit"],
    canSuggest: rec["canSuggest"],
    canComment: rec["canComment"],
    snapshotEpoch: rec["snapshotEpoch"],
    restoreEpoch: rec["restoreEpoch"],
  };
  if (typeof rec["displayName"] === "string") {
    msg.displayName = rec["displayName"];
  }
  if (typeof rec["colorIndex"] === "number") {
    msg.colorIndex = rec["colorIndex"];
  }
  if (typeof rec["errorCode"] === "string" || rec["errorCode"] === null) {
    msg.errorCode = rec["errorCode"];
  }
  if (typeof rec["reason"] === "string" || rec["reason"] === null) {
    msg.reason = rec["reason"];
  }
  return msg;
}

function canRoleMutate(role: DocRole): boolean {
  return role === "suggest" || role === "edit" || role === "owner";
}

/**
 * Generates a fresh 64-bit unsigned CSPRNG PeerID per browser tab.
 * Never persisted across tabs so sibling tabs never collide in Loro's causal graph.
 */
export function generateCsprngPeerId(): `${number}` {
  const words = new Uint32Array(2);
  crypto.getRandomValues(words);
  const high = BigInt((words[0] ?? 1) & 0x7fffffff);
  const low = BigInt(words[1] ?? 1);
  const combined = (high << 32n) | low;
  const nonZero = combined === 0n ? 1n : combined;
  return nonZero.toString(10) as `${number}`;
}

function writeU64Be(view: DataView, byteOffset: number, value: number): void {
  const big = BigInt(Math.max(0, Math.trunc(value)));
  view.setBigUint64(byteOffset, big, false);
}

function readU64Be(view: DataView, byteOffset: number): number {
  return Number(view.getBigUint64(byteOffset, false));
}

function encodeSyncStep1(
  snapshotEpoch: number,
  restoreEpoch: number,
  hasUnpushedLocalOps: boolean,
  vvBytes: Uint8Array,
): Uint8Array {
  const frame = new Uint8Array(19 + vvBytes.byteLength);
  const view = new DataView(frame.buffer);
  frame[0] = MSG_SYNC;
  frame[1] = SYNC_STEP_1;
  writeU64Be(view, 2, snapshotEpoch);
  writeU64Be(view, 10, restoreEpoch);
  frame[18] = hasUnpushedLocalOps ? 1 : 0;
  frame.set(vvBytes, 19);
  return frame;
}

function encodeSyncDataFrame(
  subTag: typeof SYNC_STEP_2 | typeof SYNC_UPDATE,
  snapshotEpoch: number,
  loroBytes: Uint8Array,
): Uint8Array {
  const frame = new Uint8Array(10 + loroBytes.byteLength);
  const view = new DataView(frame.buffer);
  frame[0] = MSG_SYNC;
  frame[1] = subTag;
  writeU64Be(view, 2, snapshotEpoch);
  frame.set(loroBytes, 10);
  return frame;
}

function encodeEphemeralFrame(ephemeralBytes: Uint8Array): Uint8Array {
  const frame = new Uint8Array(2 + ephemeralBytes.byteLength);
  frame[0] = MSG_EPHEMERAL;
  frame[1] = 0x00;
  frame.set(ephemeralBytes, 2);
  return frame;
}

function openOfflineDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") {
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(IDB_NAME, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(IDB_STORE)) {
          db.createObjectStore(IDB_STORE);
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

function writeSnapshotToIdb(
  db: IDBDatabase,
  storageKey: string,
  snapshot: Uint8Array,
): Promise<void> {
  return new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).put(snapshot, storageKey);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    } catch {
      resolve();
    }
  });
}

export class DocCollabClient {
  readonly doc: LoroDocType;
  readonly ephemeralStore: CursorEphemeralStore;
  readonly peerId: string;

  private readonly options: ConnectSessionOptions;
  private effectiveRole: DocRole;
  private actorKey = "";
  private displayName: string;
  private ws: WebSocket | null = null;
  private destroyed = false;
  private docTrashed = false;
  private hydrated = false;
  private simulateOffline = false;
  private isImportingRemote = false;
  private hasUnpushedLocalOps = false;
  private snapshotEpoch: number;
  private restoreEpoch: number;
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private wasmSummaryTimer: ReturnType<typeof setTimeout> | null = null;
  private wasmVersion = "";
  private suggestBridge: ParaphSuggestBridge | null = null;
  private activeSugId: string | null = null;
  private activeSugUpdatedAtMs: number | null = null;

  private idbPromise: Promise<IDBDatabase | null> | null = null;
  private idbPersistTimer: ReturnType<typeof setTimeout> | null = null;
  private idbDirty = false;
  private readonly handlePageHide = (): void => {
    this.flushOfflineState();
  };

  private unsubLocalDoc: (() => void) | null = null;
  private unsubDocSummary: (() => void) | null = null;
  private unsubEphemeral: (() => void) | null = null;

  constructor(options: ConnectSessionOptions) {
    this.options = options;
    this.effectiveRole = options.role;
    this.displayName = options.name;
    this.snapshotEpoch = options.initialSnapshotEpoch ?? 0;
    this.restoreEpoch = options.initialRestoreEpoch ?? 0;

    const rawDoc = new LoroDoc();
    const csprngPeer = generateCsprngPeerId();
    rawDoc.setPeerId(csprngPeer);
    this.peerId = rawDoc.peerIdStr;
    this.doc = rawDoc as LoroDocType;

    if (options.initialSnapshot && options.initialSnapshot.byteLength > 0) {
      this.isImportingRemote = true;
      try {
        this.doc.import(options.initialSnapshot);
        this.hydrated = true;
      } catch (err) {
        console.error("Failed to import initial FullReset snapshot:", err);
      } finally {
        this.isImportingRemote = false;
      }
    }

    const initialUser: CursorUser = {
      id: `session:${options.name}`,
      name: options.name,
      colorIndex: options.colorIndex,
      avatarUrl: null,
    };

    this.ephemeralStore = new CursorEphemeralStore(
      `pending_${this.peerId}`,
      initialUser,
      options.role,
      clampModeForRole(options.mode, options.role),
      30_000,
    );

    this.unsubLocalDoc = this.doc.subscribeLocalUpdates((bytes: Uint8Array) => {
      if (this.isImportingRemote || this.destroyed) {
        return;
      }
      if (!canRoleMutate(this.effectiveRole)) {
        return;
      }
      this.mirrorBytesToSuggestEngine(bytes);
      this.sendOrQueueUpdate(bytes);
      this.schedulePersistOfflineState();
      this.scheduleWasmInspection();
    });

    this.unsubDocSummary = this.doc.subscribe(() => {
      this.scheduleWasmInspection();
    });

    this.unsubEphemeral = this.ephemeralStore.subscribe((event) => {
      if (this.destroyed) {
        return;
      }
      this.emitPeersList();
      if (
        event.by === "local" &&
        this.ws &&
        this.ws.readyState === WebSocket.OPEN &&
        !this.simulateOffline
      ) {
        const payload = this.ephemeralStore.encodeLocal();
        if (payload.byteLength > 0) {
          this.ws.send(encodeEphemeralFrame(payload));
        }
      }
    });

    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", this.handlePageHide);
    }

    void ensureParaphCoreWasm().then((version) => {
      if (this.destroyed) {
        return;
      }
      this.wasmVersion = version;
      this.initSuggestEngine();
      this.scheduleWasmInspection();
    });

    if (this.hydrated) {
      this.options.callbacks.onHydrationChange(true);
    }

    this.emitPeersList();
    this.connectWebSocket();
  }

  isHydrated(): boolean {
    return this.hydrated;
  }

  private markHydrated(): void {
    if (!this.hydrated) {
      this.hydrated = true;
      this.options.callbacks.onHydrationChange(true);
    }
  }

  getWsUrl(): string {
    return this.buildWsUrl();
  }

  exportSnapshot(): Uint8Array {
    return this.doc.export({ mode: "snapshot" });
  }

  private initSuggestEngine(): void {
    if (this.destroyed || this.suggestBridge !== null) {
      return;
    }
    let wasmPeerId = generateCsprngPeerId();
    while (wasmPeerId === this.peerId) {
      wasmPeerId = generateCsprngPeerId();
    }
    const bridge = createWasmSuggestBridge(wasmPeerId);
    try {
      const snap = this.doc.export({ mode: "snapshot" });
      if (snap.byteLength > 0) {
        bridge.importBytes(snap);
      }
      this.suggestBridge = bridge;
    } catch (err) {
      bridge.free();
      console.error("Failed to initialize WasmSuggestEngine:", err);
    }
  }

  private mirrorBytesToSuggestEngine(bytes: Uint8Array): void {
    if (!this.suggestBridge || bytes.byteLength === 0) {
      return;
    }
    try {
      this.suggestBridge.importBytes(bytes);
    } catch (err) {
      console.error("Failed to mirror Loro bytes into WasmSuggestEngine:", err);
    }
  }

  private sendOrQueueUpdate(bytes: Uint8Array): void {
    if (bytes.byteLength === 0) {
      return;
    }
    if (
      this.ws &&
      this.ws.readyState === WebSocket.OPEN &&
      !this.simulateOffline
    ) {
      const frame = encodeSyncDataFrame(
        SYNC_UPDATE,
        this.snapshotEpoch,
        bytes,
      );
      this.ws.send(frame);
    } else {
      this.hasUnpushedLocalOps = true;
    }
  }

  private currentVerifiedActor(): WasmVerifiedActor | null {
    if (!canRoleMutate(this.effectiveRole) || this.actorKey.length === 0) {
      return null;
    }
    return {
      actor_key: this.actorKey,
      display_name: this.displayName,
      role: this.effectiveRole,
    };
  }

  private applyWasmProducedUpdate(updateBytes: Uint8Array): void {
    if (updateBytes.byteLength === 0) {
      return;
    }
    this.isImportingRemote = true;
    try {
      this.doc.import(updateBytes);
    } finally {
      this.isImportingRemote = false;
    }
    this.sendOrQueueUpdate(updateBytes);
    this.schedulePersistOfflineState();
    this.scheduleWasmInspection();
  }

  applyWasmSuggestTextEdit(
    containerId: string,
    startUtf16: number,
    endUtf16: number,
    insertText: string,
  ): WasmSuggestOpResult | null {
    if (this.destroyed || !this.hydrated || !this.suggestBridge) {
      return null;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return null;
    }
    const nowMs = Date.now();
    const newSugId = `sug_${crypto.randomUUID().replace(/-/g, "")}`;
    let result: WasmSuggestOpResult;
    try {
      result = this.suggestBridge.suggestTextEdit(
        containerId,
        startUtf16,
        endUtf16,
        insertText,
        actor,
        newSugId,
        {
          activeSugId: this.activeSugId,
          activeSugUpdatedAtMs: this.activeSugUpdatedAtMs,
          nowMs,
          coalesceWindowMs: 5_000,
        },
      );
    } catch (err) {
      console.warn("WASM suggestTextEdit rejected:", err);
      return null;
    }
    if (result.removedEmptySuggestion) {
      this.activeSugId = null;
      this.activeSugUpdatedAtMs = null;
    } else {
      this.activeSugId = result.sugId;
      this.activeSugUpdatedAtMs = nowMs;
    }
    this.applyWasmProducedUpdate(result.updateBytes);
    return result;
  }

  applyWasmSuggestFormatEdit(
    containerId: string,
    startUtf16: number,
    endUtf16: number,
    markType: WasmSuggestFormatMarkType,
    op: WasmSuggestFormatOp,
    markAttrs: Record<string, unknown> | null = null,
  ): WasmSuggestOpResult | null {
    if (this.destroyed || !this.hydrated || !this.suggestBridge) {
      return null;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return null;
    }
    const nowMs = Date.now();
    const newSugId = `sug_${crypto.randomUUID().replace(/-/g, "")}`;
    let result: WasmSuggestOpResult;
    try {
      result = this.suggestBridge.suggestFormatEdit(
        containerId,
        startUtf16,
        endUtf16,
        markType,
        markAttrs,
        op,
        actor,
        newSugId,
        nowMs,
      );
    } catch (err) {
      console.warn("WASM suggestFormatEdit rejected:", err);
      return null;
    }
    this.activeSugId = null;
    this.activeSugUpdatedAtMs = null;
    this.applyWasmProducedUpdate(result.updateBytes);
    return result;
  }

  withdrawOwnSuggestion(sugId: string): boolean {
    if (this.destroyed || !this.hydrated || !this.suggestBridge) {
      return false;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return false;
    }
    let updateBytes: Uint8Array;
    try {
      updateBytes = this.suggestBridge.withdrawOwnSuggestion(sugId, actor);
    } catch (err) {
      console.warn("WASM withdrawOwnSuggestion rejected:", err);
      return false;
    }
    if (this.activeSugId === sugId) {
      this.activeSugId = null;
      this.activeSugUpdatedAtMs = null;
    }
    this.applyWasmProducedUpdate(updateBytes);
    return true;
  }

  private buildWsUrl(): string {
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const params = new URLSearchParams({
      name: this.options.name,
      role: this.options.role,
      color: String(this.options.colorIndex),
    });
    const encodedDoc = encodeURIComponent(this.options.docId);
    return `${proto}//${window.location.host}/api/v1/docs/${encodedDoc}/ws?${params.toString()}`;
  }

  private connectWebSocket(): void {
    if (this.destroyed || this.simulateOffline || this.docTrashed) {
      return;
    }
    this.clearReconnectTimer();
    this.options.callbacks.onStatusChange(
      this.reconnectAttempt > 0 ? "reconnecting" : "connecting",
    );

    const socket = new WebSocket(this.buildWsUrl());
    socket.binaryType = "arraybuffer";
    this.ws = socket;

    socket.addEventListener("open", () => {
      if (this.ws !== socket || this.destroyed || this.simulateOffline) {
        socket.close(1000, "superseded");
        return;
      }
      this.reconnectAttempt = 0;
      this.options.callbacks.onStatusChange("connected");

      const vvBytes = this.doc.oplogVersion().encode();
      socket.send(
        encodeSyncStep1(
          this.snapshotEpoch,
          this.restoreEpoch,
          this.hasUnpushedLocalOps,
          vvBytes,
        ),
      );
    });

    socket.addEventListener("message", (ev) => {
      if (this.ws !== socket || this.destroyed) {
        return;
      }
      if (!(ev.data instanceof ArrayBuffer)) {
        return;
      }
      this.handleBinaryFrame(new Uint8Array(ev.data));
    });

    socket.addEventListener("close", (ev) => {
      if (this.ws !== socket) {
        return;
      }
      this.ws = null;
      if (this.destroyed) {
        return;
      }
      if (ev.code === WS_CLOSE_DOC_TRASHED || this.docTrashed) {
        const wasTrashed = this.docTrashed;
        this.docTrashed = true;
        this.clearReconnectTimer();
        if (!wasTrashed) {
          this.options.callbacks.onDocEvent?.({
            type: "doc.trashed",
            data: { id: "" },
          });
        }
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      if (this.simulateOffline) {
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      this.options.callbacks.onStatusChange("reconnecting");
      this.scheduleReconnect();
    });

    socket.addEventListener("error", () => {
      // Handled uniformly by the subsequent close event.
    });
  }

  private handleBinaryFrame(bytes: Uint8Array): void {
    if (bytes.byteLength < 2) {
      return;
    }
    const outerTag = bytes[0];
    const subTag = bytes[1];
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);

    if (outerTag === MSG_SYNC) {
      if (subTag === SYNC_STEP_1) {
        if (bytes.byteLength < 19) {
          return;
        }
        const serverSnapshotEpoch = readU64Be(view, 2);
        const serverRestoreEpoch = readU64Be(view, 10);
        const serverVvBytes = bytes.subarray(19);

        if (this.hydrated) {
          if (
            serverSnapshotEpoch !== this.snapshotEpoch ||
            serverRestoreEpoch !== this.restoreEpoch
          ) {
            // Wait for the server's response to our SyncStep1 (FullReset or
            // ERR_EPOCH_COMPACTED / ERR_RESTORE_EPOCH) rather than stamping
            // stale local ops with the server's newer epoch.
            return;
          }
        } else {
          this.snapshotEpoch = serverSnapshotEpoch;
          this.restoreEpoch = serverRestoreEpoch;
        }

        // Read-only roles never push CRDT mutations back to the server.
        if (!canRoleMutate(this.effectiveRole)) {
          this.hasUnpushedLocalOps = false;
          return;
        }

        let serverVv: VersionVector;
        try {
          serverVv = VersionVector.decode(serverVvBytes);
        } catch (err) {
          console.error(
            "Failed to decode server VersionVector in SyncStep1:",
            err,
          );
          return;
        }

        const localVv = this.doc.oplogVersion();
        const cmp = localVv.length() > 0 ? localVv.compare(serverVv) : 0;
        // Skip export when local oplog has zero operations absent from serverVv
        // (loro-crdt export returns a 22-byte empty envelope even for no-op diffs).
        if (localVv.length() > 0 && cmp !== 0 && cmp !== -1) {
          const diffBytes = this.doc.export({ mode: "update", from: serverVv });
          if (
            diffBytes.byteLength > 0 &&
            this.ws?.readyState === WebSocket.OPEN
          ) {
            this.ws.send(
              encodeSyncDataFrame(SYNC_STEP_2, this.snapshotEpoch, diffBytes),
            );
            this.hasUnpushedLocalOps = false;
          }
        } else {
          this.hasUnpushedLocalOps = false;
        }
      } else if (subTag === SYNC_STEP_2 || subTag === SYNC_UPDATE) {
        if (bytes.byteLength < 10) {
          return;
        }
        const incomingSnapshotEpoch = readU64Be(view, 2);
        if (this.hydrated && incomingSnapshotEpoch !== this.snapshotEpoch) {
          return;
        }
        if (!this.hydrated) {
          this.snapshotEpoch = incomingSnapshotEpoch;
        }
        const loroBytes = bytes.subarray(10);
        if (loroBytes.byteLength > 0) {
          this.importRemoteLoroBytes(loroBytes);
        }
        if (subTag === SYNC_STEP_2) {
          this.markHydrated();
        }
      } else if (subTag === SYNC_FULL_RESET) {
        if (bytes.byteLength < 18) {
          return;
        }
        const nextSnapshotEpoch = readU64Be(view, 2);
        const nextRestoreEpoch = readU64Be(view, 10);
        this.snapshotEpoch = nextSnapshotEpoch;
        this.restoreEpoch = nextRestoreEpoch;
        const snapshotBytes = bytes.subarray(18);
        if (snapshotBytes.byteLength > 0) {
          this.hasUnpushedLocalOps = false;
          if (this.hydrated && this.options.callbacks.onFullReset) {
            // Rebind onto a fresh LoroDoc so a diverged/shallow snapshot never
            // collides with an older local history.
            this.options.callbacks.onFullReset(
              snapshotBytes.slice(),
              nextSnapshotEpoch,
              nextRestoreEpoch,
            );
          } else {
            this.importRemoteLoroBytes(snapshotBytes);
            this.markHydrated();
          }
        }
      }
      return;
    }

    if (outerTag === MSG_EPHEMERAL && subTag === 0x00) {
      const payload = bytes.subarray(2);
      if (payload.byteLength > 0) {
        try {
          this.ephemeralStore.apply(payload);
          this.emitPeersList();
        } catch (err) {
          console.error("Failed to apply incoming EphemeralStore payload:", err);
        }
      }
      return;
    }

    if (outerTag === MSG_AUTH_STATUS && subTag === 0x00) {
      let parsed: AuthStatusMessage | null = null;
      try {
        const jsonStr = new TextDecoder().decode(bytes.subarray(2));
        parsed = parseAuthStatusMessage(JSON.parse(jsonStr));
      } catch (err) {
        console.error("Failed to parse MsgAuthStatus JSON:", err);
        return;
      }
      if (!parsed) {
        console.error("Rejected malformed MsgAuthStatus payload");
        return;
      }

      if (!this.hydrated) {
        this.snapshotEpoch = parsed.snapshotEpoch;
        this.restoreEpoch = parsed.restoreEpoch;
      }
      this.effectiveRole = parsed.role;
      this.actorKey = parsed.actorKey;
      this.options.mode = clampModeForRole(this.options.mode, parsed.role);

      const resolvedName = parsed.displayName ?? this.options.name;
      this.displayName = resolvedName;
      const resolvedColor =
        typeof parsed.colorIndex === "number"
          ? parsed.colorIndex
          : this.options.colorIndex;

      this.ephemeralStore.setLocalIdentityAndKey(
        parsed.ephemeralKey,
        {
          id: parsed.actorKey,
          name: resolvedName,
          colorIndex: resolvedColor,
          avatarUrl: null,
        },
        parsed.role,
        this.options.mode,
      );
      this.options.callbacks.onAuthStatus(parsed);
      this.emitPeersList();
      return;
    }

    if (outerTag === MSG_DOC_EVENT && subTag === 0x00) {
      let event: DocEventMessage | null = null;
      try {
        const jsonStr = new TextDecoder().decode(bytes.subarray(2));
        event = parseDocEventMessage(JSON.parse(jsonStr));
      } catch (err) {
        console.error("Failed to parse MsgDocEvent JSON:", err);
        return;
      }
      if (!event) {
        return;
      }
      if (event.type === "doc.trashed") {
        this.docTrashed = true;
        this.clearReconnectTimer();
      }
      this.options.callbacks.onDocEvent?.(event);
      return;
    }
  }

  markDocTrashed(): void {
    this.docTrashed = true;
    this.clearReconnectTimer();
    const active = this.ws;
    this.ws = null;
    if (active) {
      active.close(1000, "document-trashed");
    }
    this.options.callbacks.onStatusChange("offline");
  }

  private importRemoteLoroBytes(loroBytes: Uint8Array): void {
    this.isImportingRemote = true;
    try {
      this.doc.import(loroBytes);
    } catch (err) {
      console.error("Failed to import remote Loro bytes:", err);
      return;
    } finally {
      this.isImportingRemote = false;
    }
    this.mirrorBytesToSuggestEngine(loroBytes);
    this.schedulePersistOfflineState();
    this.scheduleWasmInspection();
  }

  setMode(mode: EditorInteractionMode): void {
    const clamped = clampModeForRole(mode, this.effectiveRole);
    this.options.mode = clamped;
    this.activeSugId = null;
    this.activeSugUpdatedAtMs = null;
    this.ephemeralStore.setMode(clamped);
  }

  setSimulateOffline(offline: boolean): void {
    if (this.simulateOffline === offline) {
      return;
    }
    this.simulateOffline = offline;
    if (offline) {
      this.clearReconnectTimer();
      const active = this.ws;
      this.ws = null;
      if (active) {
        active.close(1000, "client-simulated-offline");
      }
      // Clear remote peers from local ephemeral view while disconnected so presence reflects offline state cleanly.
      const localKey = this.ephemeralStore.getLocalKey();
      for (const key of Object.keys(this.ephemeralStore.getAllStates())) {
        if (key !== localKey) {
          this.ephemeralStore.delete(key);
        }
      }
      this.emitPeersList();
      this.options.callbacks.onStatusChange("offline");
    } else {
      this.reconnectAttempt = 0;
      this.connectWebSocket();
    }
  }

  isSimulatingOffline(): boolean {
    return this.simulateOffline;
  }

  private emitPeersList(): void {
    const all = this.ephemeralStore.getAll();
    const localKey = this.ephemeralStore.getLocalKey();
    const items: PeerPresenceItem[] = [];

    for (const [key, state] of Object.entries(all)) {
      if (this.simulateOffline && key !== localKey) {
        continue;
      }
      items.push({
        ephemeralKey: key,
        userId: state.user.id,
        name: state.user.name,
        colorIndex: state.user.colorIndex,
        role: state.role,
        mode: state.mode,
        isSelf: key === localKey,
      });
    }

    items.sort((a, b) => {
      if (a.isSelf !== b.isSelf) {
        return a.isSelf ? -1 : 1;
      }
      return a.name.localeCompare(b.name);
    });

    this.options.callbacks.onPeersChange(items);
  }

  private getOfflineDb(): Promise<IDBDatabase | null> {
    if (!this.idbPromise) {
      this.idbPromise = openOfflineDb();
    }
    return this.idbPromise;
  }

  private schedulePersistOfflineState(): void {
    if (this.destroyed) {
      return;
    }
    this.idbDirty = true;
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
    }
    this.idbPersistTimer = setTimeout(() => {
      this.idbPersistTimer = null;
      this.flushOfflineState();
    }, IDB_DEBOUNCE_MS);
  }

  private flushOfflineState(closeDbAfter = false): void {
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
      this.idbPersistTimer = null;
    }
    if (!this.idbDirty) {
      if (closeDbAfter) {
        const pendingDb = this.idbPromise;
        this.idbPromise = null;
        if (pendingDb) {
          void pendingDb.then((db) => {
            db?.close();
          });
        }
      }
      return;
    }
    this.idbDirty = false;
    const identitySegment = this.actorKey || this.options.name;
    const key = `paraph:doc:${this.options.docId}:${identitySegment}`;
    let snap: Uint8Array;
    try {
      snap = this.doc.export({ mode: "snapshot" });
    } catch {
      if (closeDbAfter) {
        const pendingDb = this.idbPromise;
        this.idbPromise = null;
        if (pendingDb) {
          void pendingDb.then((db) => {
            db?.close();
          });
        }
      }
      return;
    }
    const dbPromise = this.getOfflineDb();
    if (closeDbAfter) {
      this.idbPromise = null;
    }
    void dbPromise.then((db) => {
      if (!db || (!closeDbAfter && this.destroyed)) {
        if (closeDbAfter) {
          db?.close();
        }
        return;
      }
      return writeSnapshotToIdb(db, key, snap).finally(() => {
        if (closeDbAfter) {
          db.close();
        }
      });
    });
  }

  private scheduleWasmInspection(): void {
    if (!this.wasmVersion || this.destroyed) {
      return;
    }
    if (this.wasmSummaryTimer !== null) {
      return;
    }
    this.wasmSummaryTimer = setTimeout(() => {
      this.wasmSummaryTimer = null;
      if (this.destroyed || !this.wasmVersion) {
        return;
      }
      const rootMap = this.doc.getMap("doc");
      if (rootMap.size === 0) {
        return;
      }
      try {
        const snapshot = this.doc.export({ mode: "snapshot" });
        const { valid, summary } = inspectLoroSnapshotViaWasm(snapshot);
        this.options.callbacks.onWasmSummary(valid, summary, this.wasmVersion);
      } catch {
        // Ignore transient mid-initialization snapshot states.
      }
    }, 60);
  }

  private scheduleReconnect(): void {
    if (
      this.destroyed ||
      this.simulateOffline ||
      this.docTrashed ||
      this.reconnectTimer !== null
    ) {
      return;
    }
    const baseDelay = Math.min(8000, 500 * 2 ** this.reconnectAttempt);
    const jitter = Math.floor(Math.random() * 150);
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connectWebSocket();
    }, baseDelay + jitter);
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  destroy(): void {
    this.flushOfflineState(true);
    this.destroyed = true;
    this.clearReconnectTimer();
    if (this.wasmSummaryTimer !== null) {
      clearTimeout(this.wasmSummaryTimer);
      this.wasmSummaryTimer = null;
    }
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
      this.idbPersistTimer = null;
    }
    if (typeof window !== "undefined") {
      window.removeEventListener("pagehide", this.handlePageHide);
    }
    this.unsubLocalDoc?.();
    this.unsubDocSummary?.();
    this.unsubEphemeral?.();
    this.suggestBridge?.free();
    this.suggestBridge = null;
    if (this.ws) {
      this.ws.close(1000, "component-unmounted");
      this.ws = null;
    }
  }
}
