export { LoroSyncPlugin, syncCursorsToPmSelection } from "./sync-plugin";
export {
  loroSyncPluginKey,
  type LoroSyncPluginProps,
  type LoroSyncPluginState,
} from "./sync-plugin-key";
export {
  createNodeFromLoroObj,
  getSuggestionBlock,
  updateLoroToPmState,
  resolvePmRangeToLoroText,
  type ResolvedLoroTextRange,
  pmMarkToLoroKey,
  loroKeyToPmMark,
  safeSetSelection,
  ROOT_DOC_KEY,
  NODE_NAME_KEY,
  CHILDREN_KEY,
  ATTRIBUTES_KEY,
  WEAK_NODE_TO_LORO_CONTAINER_MAPPING,
  type LoroNodeMapping,
  type LoroDocType,
  type LoroChildrenListType,
  type LoroNode,
} from "./lib";
export { configLoroTextStyle } from "./text-style";
export {
  absolutePositionToCursor,
  convertPmSelectionToCursors,
  cursorEq,
  cursorToAbsolutePosition,
  type CursorPluginOptions,
  type CursorPresenceState,
  type CursorPresenceStore,
  type CursorUser,
  type DocRole,
  type EditorInteractionMode,
} from "./cursor/common";
export {
  LoroEphemeralCursorPlugin,
  loroEphemeralCursorPluginKey,
} from "./cursor/ephemeral";
export { CursorEphemeralStore, type ParaphPresencePayload } from "./cursor/ephemeral-store";
export { LoroUndoPlugin, undo, redo, canUndo, canRedo } from "./undo-plugin";
export {
  loroUndoPluginKey,
  type LoroUndoPluginProps,
  type LoroUndoPluginState,
} from "./undo-plugin-key";
export {
  captureCommentAnchor,
  commentPluginKey,
  CommentHighlightPlugin,
  type CommentAnchor,
  type CommentHighlights,
  type CommentRange,
} from "./comment-plugin";

export {
  LoroDoc,
  UndoManager,
  createInitializedSnapshot,
  diffProsemirrorVersions,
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
} from "./wasm";
