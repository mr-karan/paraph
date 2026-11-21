pub mod error;
pub mod markdown;
pub mod schema;
pub mod suggest;

#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use error::{CoreError, SchemaError, SuggestViolation};
pub use markdown::{
    project_markdown, project_markdown_and_summary, MarkdownExportMode, ProjectedMarkdown,
};
pub use schema::{
    configure_loro_styles, export_prosemirror_json, import_prosemirror_json, init_empty_doc,
    is_safe_image_src, is_safe_link_href, summarize_doc, validate_doc_schema, DocSummary, Role,
    VerifiedActor, ViewProjection, ATTRIBUTES_KEY, CHILDREN_KEY, MAX_SCHEMA_DEPTH, NODE_NAME_KEY,
    ROOT_DOC_KEY,
};
pub use suggest::{
    build_suggest_format_edit, build_suggest_format_edit_utf16, build_suggest_text_edit,
    build_suggest_text_edit_utf16, unicode_offset_to_utf16, utf16_offset_to_unicode,
    validate_suggest_update, validate_suggest_update_with_size_hint, withdraw_own_suggestion,
    FormatOp, SuggestCoalesceContext, SuggestOpResult, ValidatedSuggestDelta,
    DEFAULT_COALESCE_WINDOW_MS,
};
