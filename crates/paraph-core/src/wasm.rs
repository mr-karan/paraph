use loro::{ContainerID, ExportMode, LoroDoc, PeerID};
use serde::Serialize;
use serde_json::Value as JsonValue;
use wasm_bindgen::prelude::*;

use crate::markdown::{project_markdown, MarkdownExportMode};
use crate::schema::{
    configure_loro_styles, export_prosemirror_json, init_empty_doc, summarize_doc,
    validate_doc_schema, VerifiedActor, ViewProjection,
};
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
    let doc = LoroDoc::new();
    init_empty_doc(&doc).map_err(|e| JsValue::from_str(&e.to_string()))?;
    doc.export(ExportMode::Snapshot)
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = validateSnapshotSchema)]
pub fn validate_snapshot_schema(snapshot_bytes: &[u8]) -> Result<bool, JsValue> {
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    doc.import(snapshot_bytes)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    validate_doc_schema(&doc).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(true)
}

#[wasm_bindgen(js_name = summarizeSnapshot)]
pub fn summarize_snapshot(snapshot_bytes: &[u8]) -> Result<String, JsValue> {
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    doc.import(snapshot_bytes)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let summary = summarize_doc(&doc).map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_json::to_string(&summary).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = exportSnapshotToPmJson)]
pub fn export_snapshot_to_pm_json(
    snapshot_bytes: &[u8],
    clean_baseline: bool,
) -> Result<String, JsValue> {
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    doc.import(snapshot_bytes)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let mode = if clean_baseline {
        ViewProjection::AcceptedBaseline
    } else {
        ViewProjection::Full
    };
    let bytes =
        export_prosemirror_json(&doc, mode).map_err(|e| JsValue::from_str(&e.to_string()))?;
    String::from_utf8(bytes).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen(js_name = projectSnapshotToMarkdown)]
pub fn project_snapshot_to_markdown(
    snapshot_bytes: &[u8],
    critic_markup: bool,
) -> Result<String, JsValue> {
    let doc = LoroDoc::new();
    configure_loro_styles(&doc);
    doc.import(snapshot_bytes)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let mode = if critic_markup {
        MarkdownExportMode::CriticMarkup
    } else {
        MarkdownExportMode::AcceptedBaseline
    };
    let projected = project_markdown(&doc, mode).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(projected.markdown)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WasmSuggestOpResponse {
    sug_id: String,
    parent_id: Option<String>,
    created_new: bool,
    removed_empty_suggestion: bool,
    update_bytes_base64: String,
}

impl From<SuggestOpResult> for WasmSuggestOpResponse {
    fn from(res: SuggestOpResult) -> Self {
        Self {
            sug_id: res.sug_id,
            parent_id: res.parent_id,
            created_new: res.created_new,
            removed_empty_suggestion: res.removed_empty_suggestion,
            update_bytes_base64: encode_base64(&res.update_bytes),
        }
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[wasm_bindgen]
pub struct WasmSuggestEngine {
    doc: LoroDoc,
}

#[wasm_bindgen]
impl WasmSuggestEngine {
    #[wasm_bindgen(constructor)]
    pub fn new(peer_id_str: &str) -> Result<WasmSuggestEngine, JsValue> {
        let peer_id: PeerID = peer_id_str
            .parse()
            .map_err(|_| JsValue::from_str(&format!("invalid PeerID '{peer_id_str}'")))?;
        let doc = LoroDoc::new();
        doc.set_peer_id(peer_id)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        configure_loro_styles(&doc);
        Ok(Self { doc })
    }

    #[wasm_bindgen(js_name = importBytes)]
    pub fn import_bytes(&self, bytes: &[u8]) -> Result<(), JsValue> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.doc
            .import(bytes)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestTextEdit)]
    pub fn suggest_text_edit(
        &self,
        container_id: &str,
        delete_start_utf16: usize,
        delete_end_utf16: usize,
        insert_text: &str,
        actor_json: &str,
        new_sug_id: &str,
        ctx_json: &str,
    ) -> Result<String, JsValue> {
        let cid = ContainerID::try_from(container_id)
            .map_err(|_| JsValue::from_str(&format!("invalid ContainerID '{container_id}'")))?;
        let actor: VerifiedActor =
            serde_json::from_str(actor_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let ctx: SuggestCoalesceContext =
            serde_json::from_str(ctx_json).map_err(|e| JsValue::from_str(&e.to_string()))?;

        let result = build_suggest_text_edit_utf16(
            &self.doc,
            &cid,
            delete_start_utf16..delete_end_utf16,
            insert_text,
            &actor,
            new_sug_id,
            &ctx,
        )
        .map_err(|e| JsValue::from_str(&e.to_string()))?;

        serde_json::to_string(&WasmSuggestOpResponse::from(result))
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = suggestFormatEdit)]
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
    ) -> Result<String, JsValue> {
        let cid = ContainerID::try_from(container_id)
            .map_err(|_| JsValue::from_str(&format!("invalid ContainerID '{container_id}'")))?;
        let actor: VerifiedActor =
            serde_json::from_str(actor_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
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
                Some(serde_json::from_str(&raw).map_err(|e| JsValue::from_str(&e.to_string()))?)
            }
            _ => None,
        };

        let result = build_suggest_format_edit_utf16(
            &self.doc,
            &cid,
            start_utf16..end_utf16,
            mark_type,
            mark_attrs,
            format_op,
            &actor,
            new_sug_id,
            now_ms as i64,
        )
        .map_err(|e| JsValue::from_str(&e.to_string()))?;

        serde_json::to_string(&WasmSuggestOpResponse::from(result))
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    #[wasm_bindgen(js_name = withdrawOwnSuggestion)]
    pub fn withdraw_own_suggestion(
        &self,
        sug_id: &str,
        actor_json: &str,
    ) -> Result<Vec<u8>, JsValue> {
        let actor: VerifiedActor =
            serde_json::from_str(actor_json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        withdraw_own_suggestion(&self.doc, sug_id, &actor)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}
