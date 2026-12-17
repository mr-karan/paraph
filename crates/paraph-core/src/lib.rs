/// Same precondition for native and browser replicas. Loro encodes sorted frontier IDs.
pub fn frontiers_hash(doc: &loro::LoroDoc) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(doc.oplog_frontiers().encode()))
}

pub mod approval;
mod block_edit;
pub mod error;
pub mod markdown;
pub mod markdown_diff;
pub mod resolution;
pub mod schema;
pub mod suggest;

#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use approval::{
    check_approval_staleness, compute_frontiers_attestation_hash, diff_prosemirror_versions,
    ApprovalFreshness, AuthorAttribution, DiffBlock, DiffOp, DiffSegment, DiffSide,
};
pub use block_edit::{edit_block, BlockProtection};
pub use error::{CoreError, SchemaError, SuggestViolation};
pub use markdown::{
    project_markdown, project_markdown_and_summary, project_markdown_with_comments, LineBadge,
    LineBadgeKind, MarkdownExportMode, ProjectedMarkdown, ResolvedCommentSpan,
};
pub use markdown_diff::{
    apply_raw_markdown_edit, apply_raw_markdown_edit_with_anchors, parse_markdown_to_blocks,
    MarkdownDiffStats, WriteMode,
};
pub use resolution::{
    accept_all_suggestions, accept_suggestion, extract_open_suggestions, reject_all_suggestions,
    reject_suggestion, resolve_reviewed_suggestions, BulkResolutionOutcome, ResolutionOutcome,
    SkippedResolution, SuggestionKind, SuggestionSummary,
};
pub use schema::{
    configure_loro_styles, export_prosemirror_json, import_prosemirror_json, init_empty_doc,
    is_safe_image_src, is_safe_link_href, summarize_doc, validate_doc_schema, DocSummary, Role,
    VerifiedActor, ViewProjection, ATTRIBUTES_KEY, CHILDREN_KEY, MAX_SCHEMA_DEPTH, NODE_NAME_KEY,
    ROOT_DOC_KEY,
};
pub use suggest::{
    build_suggest_block_attr, build_suggest_delete_multiblock, build_suggest_format_edit,
    build_suggest_format_edit_utf16, build_suggest_insert_blocks, build_suggest_join_blocks,
    build_suggest_replace_blocks, build_suggest_split_paragraph,
    build_suggest_split_paragraph_utf16, build_suggest_text_edit, build_suggest_text_edit_utf16,
    unicode_offset_to_utf16, utf16_offset_to_unicode, validate_suggest_update,
    validate_suggest_update_with_size_hint, withdraw_own_suggestion, FormatOp,
    SuggestCoalesceContext, SuggestOpResult, ValidatedSuggestDelta, DEFAULT_COALESCE_WINDOW_MS,
};
