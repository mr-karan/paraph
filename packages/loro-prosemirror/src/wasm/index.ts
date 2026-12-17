import {
  EphemeralStoreWasm,
  LoroList,
  LoroMap,
  LoroText,
  type Container,
  type EphemeralEvent,
  type Value,
} from "./paraph-core/paraph_core.js";

export {
  default as initParaphCore,
  paraphCoreVersion,
  isSafeLinkHref,
  BlockProtection,
  createInitializedSnapshot,
  diffProsemirrorVersions,
  LoroDoc,
  LoroList,
  LoroMap,
  LoroText,
  Cursor,
  UndoManager,
  VersionVector,
  type Container,
  type ContainerID,
  type CursorPosition,
  type CursorSide,
  type Delta,
  type LoroEventBatch,
  type Subscription,
  type Value,
  type WasmDocSummary,
  type WasmSuggestOpResult,
  type WasmSuggestionSummary,
  type WasmSuggestionKind,
  type WasmResolutionOutcome,
  type WasmBulkResolutionOutcome,
  type WasmBlockConversion,
  type WasmJsonValue,
  type WasmNodeAttrs,
  type WasmPmMark,
  type WasmPmNode,
  type ResolvedCommentSpan,
  type LineBadge,
  type ProjectedMarkdown,
  type MarkdownWriteMode,
  type MarkdownDiffStats,
  type ApprovalFreshness,
  type DiffBlock,
  type DiffSegment,
  type DiffOp,
  type AuthorAttribution,
  type VersionNode,
  type VersionJsonValue,
} from "./paraph-core/paraph_core.js";

export function isContainer(value: unknown): value is Container {
  return value instanceof LoroMap || value instanceof LoroList || value instanceof LoroText;
}

export class EphemeralStore {
  private readonly inner: EphemeralStoreWasm;
  private timer: ReturnType<typeof setInterval> | undefined;

  constructor(private readonly timeout: number) {
    this.inner = new EphemeralStoreWasm(timeout);
  }

  set(key: string, value: Value): void {
    this.inner.set(key, value);
    this.startTimer();
  }

  delete(key: string): void {
    this.inner.delete(key);
  }

  get(key: string): Value | undefined {
    return this.inner.get(key);
  }

  getAllStates(): Record<string, Value> {
    return this.inner.getAllStates();
  }

  encode(key: string): Uint8Array {
    return this.inner.encode(key);
  }

  apply(bytes: Uint8Array): void {
    this.inner.apply(bytes);
    this.startTimer();
  }

  subscribe(listener: (event: EphemeralEvent) => void): () => void {
    const subscription = this.inner.subscribe(listener);
    return () => subscription.unsubscribe();
  }

  destroy(): void {
    clearInterval(this.timer);
    this.timer = undefined;
    this.inner.free();
  }

  private startTimer(): void {
    if (this.timer !== undefined || !this.inner.hasStates()) {
      return;
    }
    this.timer = setInterval(() => {
      this.inner.removeOutdated();
      if (!this.inner.hasStates()) {
        clearInterval(this.timer);
        this.timer = undefined;
      }
    }, this.timeout / 2);
  }
}
