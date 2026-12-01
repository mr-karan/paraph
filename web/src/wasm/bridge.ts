import type { DocRole } from "loro-prosemirror";
import { initParaphCore } from "loro-prosemirror/wasm";

export interface WasmVerifiedActor {
  actor_key: string;
  display_name: string;
  role: DocRole;
}

export type WasmSuggestFormatMarkType =
  | "bold"
  | "italic"
  | "strike"
  | "code"
  | "link";

export type WasmSuggestFormatOp = "add" | "remove";

let initPromise: ReturnType<typeof initParaphCore> | undefined;

export function ensureParaphCoreWasm(): ReturnType<typeof initParaphCore> {
  initPromise ??= initParaphCore().catch((error: unknown) => {
    initPromise = undefined;
    throw error;
  });
  return initPromise;
}
