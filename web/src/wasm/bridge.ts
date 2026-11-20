import type { DocRole } from "loro-prosemirror";
import type { WasmDocSummary } from "../stores/session";
import initWasm, {
  exportSnapshotToPmJson,
  paraphCoreVersion,
  summarizeSnapshot,
  validateSnapshotSchema,
  WasmSuggestEngine,
} from "./paraph-core/paraph_core";

let initPromise: Promise<string> | null = null;

export interface WasmVerifiedActor {
  actor_key: string;
  display_name: string;
  role: DocRole;
}

export interface WasmSuggestCoalesceContext {
  activeSugId: string | null;
  activeSugUpdatedAtMs: number | null;
  nowMs: number;
  coalesceWindowMs: number;
}

export type WasmSuggestFormatMarkType =
  | "bold"
  | "italic"
  | "strike"
  | "code"
  | "link";

export type WasmSuggestFormatOp = "add" | "remove";

export interface WasmSuggestOpResult {
  sugId: string;
  parentId: string | null;
  createdNew: boolean;
  removedEmptySuggestion: boolean;
  updateBytes: Uint8Array;
}

function decodeBase64ToBytes(b64: string): Uint8Array {
  if (b64.length === 0) {
    return new Uint8Array(0);
  }
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

function parseWasmSuggestResult(rawJson: string): WasmSuggestOpResult {
  const parsed: unknown = JSON.parse(rawJson);
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Invalid WASM suggest response JSON");
  }
  const rec = parsed as Record<string, unknown>;
  const sugId = rec["sugId"];
  const parentId = rec["parentId"];
  const createdNew = rec["createdNew"];
  const removedEmptySuggestion = rec["removedEmptySuggestion"];
  const updateBytesBase64 = rec["updateBytesBase64"];
  if (
    typeof sugId !== "string" ||
    (parentId !== null && parentId !== undefined && typeof parentId !== "string") ||
    typeof createdNew !== "boolean" ||
    typeof removedEmptySuggestion !== "boolean" ||
    typeof updateBytesBase64 !== "string"
  ) {
    throw new Error("Malformed WASM suggest response fields");
  }
  return {
    sugId,
    parentId: typeof parentId === "string" ? parentId : null,
    createdNew,
    removedEmptySuggestion,
    updateBytes: decodeBase64ToBytes(updateBytesBase64),
  };
}

export class ParaphSuggestBridge {
  private readonly inner: WasmSuggestEngine;
  private freed = false;

  constructor(peerIdStr: string) {
    this.inner = new WasmSuggestEngine(peerIdStr);
  }

  importBytes(bytes: Uint8Array): void {
    if (this.freed || bytes.byteLength === 0) {
      return;
    }
    this.inner.importBytes(bytes);
  }

  suggestTextEdit(
    containerId: string,
    deleteStartUtf16: number,
    deleteEndUtf16: number,
    insertText: string,
    actor: WasmVerifiedActor,
    newSugId: string,
    ctx: WasmSuggestCoalesceContext,
  ): WasmSuggestOpResult {
    if (this.freed) {
      throw new Error("WasmSuggestEngine has been disposed");
    }
    const raw = this.inner.suggestTextEdit(
      containerId,
      deleteStartUtf16,
      deleteEndUtf16,
      insertText,
      JSON.stringify(actor),
      newSugId,
      JSON.stringify(ctx),
    );
    return parseWasmSuggestResult(raw);
  }

  suggestFormatEdit(
    containerId: string,
    startUtf16: number,
    endUtf16: number,
    markType: WasmSuggestFormatMarkType,
    markAttrs: Record<string, unknown> | null,
    op: WasmSuggestFormatOp,
    actor: WasmVerifiedActor,
    newSugId: string,
    nowMs: number,
  ): WasmSuggestOpResult {
    if (this.freed) {
      throw new Error("WasmSuggestEngine has been disposed");
    }
    const raw = this.inner.suggestFormatEdit(
      containerId,
      startUtf16,
      endUtf16,
      markType,
      markAttrs ? JSON.stringify(markAttrs) : undefined,
      op,
      JSON.stringify(actor),
      newSugId,
      nowMs,
    );
    return parseWasmSuggestResult(raw);
  }

  withdrawOwnSuggestion(
    sugId: string,
    actor: WasmVerifiedActor,
  ): Uint8Array {
    if (this.freed) {
      throw new Error("WasmSuggestEngine has been disposed");
    }
    return this.inner.withdrawOwnSuggestion(sugId, JSON.stringify(actor));
  }

  free(): void {
    if (!this.freed) {
      this.freed = true;
      this.inner.free();
    }
  }
}

export function createWasmSuggestBridge(peerIdStr: string): ParaphSuggestBridge {
  return new ParaphSuggestBridge(peerIdStr);
}

export function ensureParaphCoreWasm(): Promise<string> {
  if (!initPromise) {
    initPromise = initWasm().then(() => paraphCoreVersion());
  }
  return initPromise;
}

export function validateLoroSnapshotViaWasm(snapshot: Uint8Array): boolean {
  return validateSnapshotSchema(snapshot);
}

export function exportPmJsonViaWasm(
  snapshot: Uint8Array,
  cleanBaseline: boolean,
): string {
  return exportSnapshotToPmJson(snapshot, cleanBaseline);
}

export function summarizeLoroSnapshotViaWasm(
  snapshot: Uint8Array,
): WasmDocSummary {
  const rawJson = summarizeSnapshot(snapshot);
  const parsed: unknown = JSON.parse(rawJson);
  const rec =
    parsed !== null && typeof parsed === "object"
      ? (parsed as Record<string, unknown>)
      : {};
  return {
    blockCount: typeof rec["blockCount"] === "number" ? rec["blockCount"] : 0,
    charCount: typeof rec["charCount"] === "number" ? rec["charCount"] : 0,
    wordCount: typeof rec["wordCount"] === "number" ? rec["wordCount"] : 0,
    headingCount:
      typeof rec["headingCount"] === "number" ? rec["headingCount"] : 0,
    taskCount: typeof rec["taskCount"] === "number" ? rec["taskCount"] : 0,
    checkedTaskCount:
      typeof rec["checkedTaskCount"] === "number" ? rec["checkedTaskCount"] : 0,
    codeBlockCount:
      typeof rec["codeBlockCount"] === "number" ? rec["codeBlockCount"] : 0,
    tableCount: typeof rec["tableCount"] === "number" ? rec["tableCount"] : 0,
    openSuggestionCount:
      typeof rec["openSuggestionCount"] === "number"
        ? rec["openSuggestionCount"]
        : 0,
  };
}

/**
 * Validates the snapshot schema and computes summary metrics in a single WASM pass
 * (`summarizeSnapshot` runs `validate_doc_schema` before summarizing).
 */
export function inspectLoroSnapshotViaWasm(snapshot: Uint8Array): {
  valid: boolean;
  summary: WasmDocSummary;
} {
  const summary = summarizeLoroSnapshotViaWasm(snapshot);
  return { valid: true, summary };
}
