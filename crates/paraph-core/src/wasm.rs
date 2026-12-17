mod runtime;
mod value;

use loro::{ContainerID, ExportMode, LoroDoc as InnerDoc, ToJson};
use serde::Serialize;
use serde_json::Value as JsonValue;
use wasm_bindgen::prelude::*;

use crate::approval::{check_approval_staleness, diff_prosemirror_versions, AuthorAttribution};
use crate::markdown::{
    project_markdown, project_markdown_with_comments, MarkdownExportMode, ResolvedCommentSpan,
};
use crate::markdown_diff::{apply_raw_markdown_edit_with_anchors, WriteMode};
use crate::schema::{
    export_prosemirror_json, init_empty_doc, summarize_doc, validate_doc_schema, VerifiedActor,
    ViewProjection,
};
use runtime::LoroDoc;
use value::{from_js, js_error, parse_json};

use crate::resolution::{
    accept_all_suggestions, accept_suggestion, extract_open_suggestions, reject_all_suggestions,
    reject_suggestion,
};
use crate::suggest::{
    build_suggest_block_attr, build_suggest_delete_multiblock, build_suggest_format_edit_utf16,
    build_suggest_insert_blocks, build_suggest_join_blocks, build_suggest_replace_blocks,
    build_suggest_split_paragraph_utf16, build_suggest_text_edit_utf16, withdraw_own_suggestion,
    FormatOp, SuggestCoalesceContext, SuggestOpResult,
};

#[wasm_bindgen(js_name = paraphCoreVersion)]
pub fn paraph_core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

#[wasm_bindgen(js_name = isSafeLinkHref)]
pub fn is_safe_link_href(href: &str) -> bool {
    crate::is_safe_link_href(href)
}

#[wasm_bindgen(js_name = createInitializedSnapshot)]
pub fn create_initialized_snapshot() -> Result<Vec<u8>, JsValue> {
    let doc = InnerDoc::new();
    init_empty_doc(&doc).map_err(js_error)?;
    doc.export(ExportMode::Snapshot).map_err(js_error)
}

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
export interface WasmDocSummary {
    blockCount: number;
    charCount: number;
    wordCount: number;
    headingCount: number;
    taskCount: number;
    checkedTaskCount: number;
    codeBlockCount: number;
    tableCount: number;
    openSuggestionCount: number;
}
export interface WasmSuggestOpResult {
    sugId: string;
    parentId: string | null;
    createdNew: boolean;
    removedEmptySuggestion: boolean;
}
export type WasmSuggestionKind =
    | "insert" | "delete" | "replace" | "format"
    | "block_insert" | "block_delete" | "block_split" | "block_join" | "block_attr" | "multi_block";
export interface WasmSuggestionSummary {
    id: string;
    revision: string;
    parentId: string | null;
    authorId: string;
    authorName: string;
    createdAt: number;
    kind: WasmSuggestionKind;
    summaryText: string;
    conflict?: string;
    anchorContainerId: ContainerID;
    blockCount: number;
    childIds: string[];
}
export interface WasmResolutionOutcome {
    sugId: string;
    cascadedChildIds: string[];
}
export interface WasmBulkResolutionOutcome {
    resolutions: WasmResolutionOutcome[];
    skipped: { sugId: string; reason: string }[];
}
export type WasmJsonValue = null | boolean | number | string | WasmJsonValue[] | WasmNodeAttrs;
export interface WasmNodeAttrs {
    [key: string]: WasmJsonValue;
}
export interface WasmPmMark {
    type: string;
    attrs?: WasmNodeAttrs;
}
export interface WasmPmNode {
    type: string;
    attrs?: WasmNodeAttrs;
    content?: WasmPmNode[];
    text?: string;
    marks?: WasmPmMark[];
}
export type WasmBlockConversion = "paragraph" | "heading" | "blockquote" | "bulletList" | "orderedList" | "taskList";
export interface ResolvedCommentSpan {
    commentId: string;
    containerId: ContainerID;
    startUtf16: number;
    endUtf16: number;
    authorName: string;
    bodyPreview: string;
}
export interface LineBadge {
    line: number;
    kind: "comment" | "suggestion";
    count: number;
}
export interface ProjectedMarkdown {
    markdown: string;
    lineBadges: LineBadge[];
}
export type MarkdownWriteMode =
    | { type: "directEdit" }
    | { type: "asSuggestion"; sugId: string; nowMs: number };
export interface MarkdownDiffStats {
    warnings: string[];
    blocksUnchanged: number;
    blocksModified: number;
    blocksInserted: number;
    blocksDeleted: number;
    supersededSuggestionIds: string[];
}
export type ApprovalFreshness =
    | { status: "fresh" }
    | { status: "outdated"; editCount: number };
export interface AuthorAttribution {
    blockIndex: number;
    side: "old" | "new";
    authorId: string;
    authorName: string;
}
export type DiffOp = "equal" | "insert" | "delete";
export interface DiffSegment {
    op: DiffOp;
    text: string;
    author: AuthorAttribution | null;
}
export type VersionJsonValue =
    | null | boolean | number | string | VersionJsonValue[]
    | { [key: string]: VersionJsonValue };
export interface VersionNode {
    type: string;
    attrs?: { [key: string]: VersionJsonValue };
    content?: VersionNode[];
    text?: string;
    marks?: { type: string; attrs?: { [key: string]: VersionJsonValue } }[];
}
export interface DiffBlock {
    oldIndex: number | null;
    newIndex: number | null;
    oldBlock: VersionNode | null;
    newBlock: VersionNode | null;
    segments: DiffSegment[];
    typeChanged: boolean;
    attrsChanged: boolean;
}
"#;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WasmSuggestOpResponse {
    sug_id: String,
    parent_id: Option<String>,
    created_new: bool,
    removed_empty_suggestion: bool,
}

fn suggest_response(res: SuggestOpResult) -> Result<JsValue, JsValue> {
    let response = WasmSuggestOpResponse {
        sug_id: res.sug_id,
        parent_id: res.parent_id,
        created_new: res.created_new,
        removed_empty_suggestion: res.removed_empty_suggestion,
    };
    let json = serde_json::to_string(&response).map_err(js_error)?;
    Ok(parse_json(&json))
}

fn json_response(value: impl Serialize) -> Result<JsValue, JsValue> {
    let json = serde_json::to_string(&value).map_err(js_error)?;
    Ok(parse_json(&json))
}

fn parse_container_id(id: &str) -> Result<ContainerID, JsValue> {
    ContainerID::try_from(id).map_err(|_| js_error(format!("invalid ContainerID '{id}'")))
}

#[wasm_bindgen]
impl LoroDoc {
    #[wasm_bindgen(js_name = editBlock)]
    pub fn edit_block(
        &self,
        index: usize,
        target: Option<usize>,
        selected: crate::BlockProtection,
        crossed: crate::BlockProtection,
    ) -> Result<(), JsValue> {
        self.with_events(|doc| crate::edit_block(doc, index, target, selected, crossed))
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = validateSchema)]
    pub fn validate_schema(&self) -> Result<(), JsValue> {
        validate_doc_schema(&self.inner).map_err(js_error)
    }

    #[wasm_bindgen(unchecked_return_type = "WasmDocSummary")]
    pub fn summarize(&self) -> Result<JsValue, JsValue> {
        let summary = summarize_doc(&self.inner).map_err(js_error)?;
        let json = serde_json::to_string(&summary).map_err(js_error)?;
        Ok(parse_json(&json))
    }

    #[wasm_bindgen(js_name = exportPmJson)]
    pub fn export_pm_json(&self, clean_baseline: bool) -> Result<String, JsValue> {
        let mode = if clean_baseline {
            ViewProjection::AcceptedBaseline
        } else {
            ViewProjection::Full
        };
        let bytes = export_prosemirror_json(&self.inner, mode).map_err(js_error)?;
        String::from_utf8(bytes).map_err(js_error)
    }

    #[wasm_bindgen(js_name = projectMarkdown)]
    pub fn project_markdown(&self, critic_markup: bool) -> Result<String, JsValue> {
        let mode = if critic_markup {
            MarkdownExportMode::CriticMarkup
        } else {
            MarkdownExportMode::AcceptedBaseline
        };
        let projected = project_markdown(&self.inner, mode).map_err(js_error)?;
        Ok(projected.markdown)
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestTextEdit, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_text_edit(
        &self,
        container_id: &str,
        delete_start_utf16: usize,
        delete_end_utf16: usize,
        insert_text: &str,
        actor_json: &str,
        new_sug_id: &str,
        ctx_json: &str,
    ) -> Result<JsValue, JsValue> {
        let cid = parse_container_id(container_id)?;
        let actor: VerifiedActor = serde_json::from_str(actor_json).map_err(js_error)?;
        let ctx: SuggestCoalesceContext = serde_json::from_str(ctx_json).map_err(js_error)?;

        let result = self
            .with_events(|doc| {
                build_suggest_text_edit_utf16(
                    doc,
                    &cid,
                    delete_start_utf16..delete_end_utf16,
                    insert_text,
                    &actor,
                    new_sug_id,
                    &ctx,
                )
            })
            .map_err(js_error)?;

        suggest_response(result)
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestFormatEdit, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_format_edit(
        &self,
        container_id: &str,
        start_utf16: usize,
        end_utf16: usize,
        mark_type: &str,
        mark_attrs_json: Option<String>,
        op: &str,
        actor_json: &str,
        new_sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let cid = parse_container_id(container_id)?;
        let actor: VerifiedActor = serde_json::from_str(actor_json).map_err(js_error)?;
        let format_op = match op {
            "add" => FormatOp::Add,
            "remove" => FormatOp::Remove,
            other => {
                return Err(JsValue::from_str(&format!(
                    "invalid format op '{other}', expected 'add' or 'remove'"
                )));
            }
        };
        let mark_attrs: Option<JsonValue> = match mark_attrs_json {
            Some(raw) if !raw.trim().is_empty() => {
                Some(serde_json::from_str(&raw).map_err(js_error)?)
            }
            _ => None,
        };

        let result = self
            .with_events(|doc| {
                build_suggest_format_edit_utf16(
                    doc,
                    &cid,
                    start_utf16..end_utf16,
                    mark_type,
                    mark_attrs,
                    format_op,
                    &actor,
                    new_sug_id,
                    now_ms as i64,
                )
            })
            .map_err(js_error)?;

        suggest_response(result)
    }

    #[wasm_bindgen(js_name = extractOpenSuggestions, unchecked_return_type = "WasmSuggestionSummary[]")]
    pub fn extract_open_suggestions(&self) -> Result<JsValue, JsValue> {
        json_response(extract_open_suggestions(&self.inner).map_err(js_error)?)
    }

    #[wasm_bindgen(js_name = acceptSuggestion, unchecked_return_type = "WasmResolutionOutcome")]
    pub fn accept_suggestion(&self, sug_id: &str) -> Result<JsValue, JsValue> {
        json_response(
            self.with_events(|doc| accept_suggestion(doc, sug_id))
                .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = rejectSuggestion, unchecked_return_type = "WasmResolutionOutcome")]
    pub fn reject_suggestion(&self, sug_id: &str) -> Result<JsValue, JsValue> {
        json_response(
            self.with_events(|doc| reject_suggestion(doc, sug_id))
                .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = acceptAllSuggestions, unchecked_return_type = "WasmBulkResolutionOutcome")]
    pub fn accept_all_suggestions(&self) -> Result<JsValue, JsValue> {
        json_response(self.with_events(accept_all_suggestions).map_err(js_error)?)
    }

    #[wasm_bindgen(js_name = rejectAllSuggestions, unchecked_return_type = "WasmBulkResolutionOutcome")]
    pub fn reject_all_suggestions(&self) -> Result<JsValue, JsValue> {
        json_response(self.with_events(reject_all_suggestions).map_err(js_error)?)
    }

    #[wasm_bindgen(js_name = suggestSplitParagraph, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_split_paragraph(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] block_id: &str,
        offset_utf16: usize,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(block_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_split_paragraph_utf16(
                    doc,
                    &id,
                    offset_utf16,
                    &actor,
                    sug_id,
                    now_ms as i64,
                )
            })
            .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = suggestJoinBlocks, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_join_blocks(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] left_block_id: &str,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(left_block_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_join_blocks(doc, &id, &actor, sug_id, now_ms as i64)
            })
            .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = suggestDeleteMultiblock, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_delete_multiblock(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] parent_list_id: &str,
        start: usize,
        end: usize,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(parent_list_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_delete_multiblock(doc, &id, start..end, &actor, sug_id, now_ms as i64)
            })
            .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = suggestInsertBlocks, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_insert_blocks(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] parent_list_id: &str,
        index: usize,
        #[wasm_bindgen(unchecked_param_type = "WasmPmNode[]")] blocks: JsValue,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(parent_list_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        let blocks = from_js(&blocks)?.to_json_value();
        let blocks = blocks
            .as_array()
            .ok_or_else(|| js_error("blocks must be an array"))?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_insert_blocks(doc, &id, index, blocks, &actor, sug_id, now_ms as i64)
            })
            .map_err(js_error)?,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestReplaceBlocks, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_replace_blocks(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] parent_list_id: &str,
        start: usize,
        end: usize,
        #[wasm_bindgen(unchecked_param_type = "WasmPmNode[]")] blocks: JsValue,
        is_formatting: bool,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(parent_list_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        let blocks = from_js(&blocks)?.to_json_value();
        let blocks = blocks
            .as_array()
            .ok_or_else(|| js_error("blocks must be an array"))?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_replace_blocks(
                    doc,
                    &id,
                    start..end,
                    blocks,
                    is_formatting,
                    &actor,
                    sug_id,
                    now_ms as i64,
                )
            })
            .map_err(js_error)?,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestBlockAttr, unchecked_return_type = "WasmSuggestOpResult")]
    pub fn suggest_block_attr(
        &self,
        #[wasm_bindgen(unchecked_param_type = "ContainerID")] parent_list_id: &str,
        start: usize,
        end: usize,
        #[wasm_bindgen(unchecked_param_type = "WasmBlockConversion")] target_type: &str,
        #[wasm_bindgen(unchecked_param_type = "WasmNodeAttrs")] attrs: JsValue,
        actor_json: &str,
        sug_id: &str,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        let id = parse_container_id(parent_list_id)?;
        let actor = serde_json::from_str(actor_json).map_err(js_error)?;
        let attrs = from_js(&attrs)?.to_json_value();
        let attrs = attrs
            .as_object()
            .ok_or_else(|| js_error("attrs must be an object"))?;
        suggest_response(
            self.with_events(|doc| {
                build_suggest_block_attr(
                    doc,
                    &id,
                    start..end,
                    target_type,
                    attrs,
                    &actor,
                    sug_id,
                    now_ms as i64,
                )
            })
            .map_err(js_error)?,
        )
    }

    #[wasm_bindgen(js_name = withdrawOwnSuggestion)]
    pub fn withdraw_own_suggestion(&self, sug_id: &str, actor_json: &str) -> Result<(), JsValue> {
        let actor: VerifiedActor = serde_json::from_str(actor_json).map_err(js_error)?;
        self.with_events(|doc| withdraw_own_suggestion(doc, sug_id, &actor))
            .map(|_| ())
            .map_err(js_error)
    }

    #[wasm_bindgen(js_name = projectMarkdownWithBadges, unchecked_return_type = "ProjectedMarkdown")]
    pub fn project_markdown_with_badges(
        &self,
        critic_markup: bool,
        open_comments_json: &str,
    ) -> Result<JsValue, JsValue> {
        let comments: Vec<ResolvedCommentSpan> =
            serde_json::from_str(open_comments_json).map_err(js_error)?;
        let mode = if critic_markup {
            MarkdownExportMode::CriticMarkup
        } else {
            MarkdownExportMode::AcceptedBaseline
        };
        let projected =
            project_markdown_with_comments(&self.inner, mode, &comments).map_err(js_error)?;
        let json = serde_json::to_string(&projected).map_err(js_error)?;
        Ok(parse_json(&json))
    }

    #[wasm_bindgen(js_name = applyRawMarkdownEdit, unchecked_return_type = "MarkdownDiffStats")]
    pub fn apply_raw_markdown_edit(
        &self,
        new_markdown: &str,
        mode_json: &str,
        actor_json: &str,
        anchored_texts: Option<Vec<String>>,
    ) -> Result<JsValue, JsValue> {
        let mode: WriteMode = serde_json::from_str(mode_json).map_err(js_error)?;
        let actor: VerifiedActor = serde_json::from_str(actor_json).map_err(js_error)?;
        let anchors = anchored_texts.unwrap_or_default().into_iter().collect();
        let stats = self
            .with_events(|doc| {
                apply_raw_markdown_edit_with_anchors(doc, new_markdown, mode, &actor, &anchors)
            })
            .map_err(js_error)?;
        let json = serde_json::to_string(&stats).map_err(js_error)?;
        Ok(parse_json(&json))
    }

    /// Compare against the Full ProseMirror snapshot captured at approval time.
    #[wasm_bindgen(js_name = checkApprovalStaleness, unchecked_return_type = "ApprovalFreshness")]
    pub fn check_approval_staleness(
        &self,
        approved_full_pm_json: &str,
    ) -> Result<JsValue, JsValue> {
        let status = check_approval_staleness(approved_full_pm_json.as_bytes(), &self.inner)
            .map_err(js_error)?;
        let json = serde_json::to_string(&status).map_err(js_error)?;
        Ok(parse_json(&json))
    }
}

#[wasm_bindgen(js_name = diffProsemirrorVersions, unchecked_return_type = "DiffBlock[]")]
pub fn diff_prosemirror_versions_js(
    older_pm_json: &str,
    newer_pm_json: &str,
    authors_json: &str,
) -> Result<JsValue, JsValue> {
    let authors: Vec<AuthorAttribution> = serde_json::from_str(authors_json).map_err(js_error)?;
    let diff =
        diff_prosemirror_versions(older_pm_json.as_bytes(), newer_pm_json.as_bytes(), &authors)
            .map_err(js_error)?;
    let json = serde_json::to_string(&diff).map_err(js_error)?;
    Ok(parse_json(&json))
}
