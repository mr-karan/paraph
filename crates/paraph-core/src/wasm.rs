mod runtime;
mod value;

use loro::{ContainerID, ExportMode, LoroDoc as InnerDoc};
use serde::Serialize;
use serde_json::Value as JsonValue;
use wasm_bindgen::prelude::*;

use crate::markdown::{project_markdown, MarkdownExportMode};
use crate::schema::{
    export_prosemirror_json, init_empty_doc, summarize_doc, validate_doc_schema, VerifiedActor,
    ViewProjection,
};
use runtime::LoroDoc;
use value::{js_error, parse_json};

use crate::suggest::{
    build_suggest_format_edit_utf16, build_suggest_text_edit_utf16, withdraw_own_suggestion,
    FormatOp, SuggestCoalesceContext, SuggestOpResult,
};

#[wasm_bindgen(js_name = paraphCoreVersion)]
pub fn paraph_core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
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

#[wasm_bindgen]
impl LoroDoc {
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
        let cid = ContainerID::try_from(container_id)
            .map_err(|_| JsValue::from_str(&format!("invalid ContainerID '{container_id}'")))?;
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
        let cid = ContainerID::try_from(container_id)
            .map_err(|_| JsValue::from_str(&format!("invalid ContainerID '{container_id}'")))?;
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

    #[wasm_bindgen(js_name = withdrawOwnSuggestion)]
    pub fn withdraw_own_suggestion(&self, sug_id: &str, actor_json: &str) -> Result<(), JsValue> {
        let actor: VerifiedActor = serde_json::from_str(actor_json).map_err(js_error)?;
        self.with_events(|doc| withdraw_own_suggestion(doc, sug_id, &actor))
            .map(|_| ())
            .map_err(js_error)
    }
}
