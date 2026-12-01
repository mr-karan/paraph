mod catalog;
mod tools;
use crate::{api::AppState, auth::RequestContext};
use axum::{
    extract::{DefaultBodyLimit, Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};

pub(crate) use catalog::TOOLS;

#[derive(Clone)]
pub(crate) struct McpError;

pub(crate) fn routes(rest: Router) -> Router<AppState> {
    Router::new()
        .route(
            "/mcp",
            post(dispatch).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .layer(Extension(rest))
}
fn error(id: &Value, code: i32, message: &str) -> Response {
    (
        Extension(McpError),
        Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})),
    )
        .into_response()
}
const RESOURCES: &[(&str, &str)] = &[
    ("", "doc_read"),
    ("/critic", "doc_read"),
    ("/outline", "doc_outline"),
    ("/comments", "comments_list"),
    ("/suggestions", "suggestions_list"),
];
async fn dispatch(
    State(s): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(rest): Extension<Router>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return error(&Value::Null, -32700, "invalid JSON");
    };
    let id = &req["id"];
    if req["jsonrpc"] != "2.0" || !(id.is_null() || id.is_number() || id.is_string()) {
        return error(&Value::Null, -32600, "invalid JSON-RPC request");
    }
    if req.get("method").is_none()
        && req.get("id").is_some()
        && (req.get("result").is_some() ^ req.get("error").is_some())
    {
        return StatusCode::ACCEPTED.into_response();
    }
    let Some(method) = req["method"].as_str() else {
        return error(&Value::Null, -32600, "invalid JSON-RPC request");
    };
    if req.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let params = &req["params"];
    if req.get("params").is_some() && !params.is_object() {
        return error(id, -32602, "expected a params object");
    }
    let empty = json!({});
    let session = tools::Session {
        state: &s,
        context: &ctx,
        rest,
        headers,
    };
    let result = match method {
        "initialize" => {
            let version = match params["protocolVersion"].as_str() {
                Some("2024-11-05") => "2024-11-05",
                _ => "2025-03-26",
            };
            Ok(
                json!({"protocolVersion":version,"capabilities":{"tools":{},"resources":{},"prompts":{}},"serverInfo":{"name":"paraph","version":env!("CARGO_PKG_VERSION")}}),
            )
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(catalog::tools()),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("arguments").unwrap_or(&empty);
            if let Err(e) = catalog::validate(name, args) {
                s.room_hub.metrics.record_tool(name, true);
                return error(id, -32602, &e);
            }
            let call = session.call(name, args).await;
            s.room_hub.metrics.record_tool(name, call.is_err());
            match call {
                Ok(value) => Ok(
                    json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":if value.is_object(){value}else{json!({"items":value})}}),
                ),
                Err(e) => Ok(json!({"isError":true,"content":[{"type":"text","text":e}]})),
            }
        }
        "resources/list" => Ok(
            json!({"resources":[{"uri":"paraph://teams","name":"Workspace teams","mimeType":"application/json"}]}),
        ),
        "resources/templates/list" => Ok(
            json!({"resourceTemplates":RESOURCES.iter().map(|(suffix,name)|json!({"uriTemplate":format!("paraph://docs/{{id}}{suffix}"),"name":format!("{name}{suffix}"),"mimeType":"application/json"})).collect::<Vec<_>>()}),
        ),
        "resources/read" => {
            let uri = params["uri"].as_str().unwrap_or_default();
            let (tool, args) = if uri == "paraph://teams" {
                ("teams_list", json!({}))
            } else {
                let Some(path) = uri.strip_prefix("paraph://docs/") else {
                    return error(id, -32602, "invalid resource URI");
                };
                let (doc, suffix) = path.split_at(path.find('/').unwrap_or(path.len()));
                let Some((_, name)) = RESOURCES.iter().find(|(s, _)| *s == suffix) else {
                    return error(id, -32602, "unknown resource");
                };
                let mut args = json!({"docId":doc});
                if suffix == "/critic" {
                    args["mode"] = json!("critic");
                }
                (*name, args)
            };
            session.call(tool,&args).await.map(|v|json!({"contents":[{"uri":uri,"mimeType":"application/json","text":v.to_string()}]}))
        }
        "prompts/list" => Ok(
            json!({"prompts":catalog::PROMPTS.iter().map(|(name,desc)|json!({"name":name,"description":desc,"arguments":[{"name":"docId","required":false}]})).collect::<Vec<_>>()}),
        ),
        "prompts/get" => {
            let Some((_, text)) = catalog::PROMPTS
                .iter()
                .find(|(name, _)| params["name"] == *name)
            else {
                return error(id, -32602, "unknown prompt");
            };
            Ok(
                json!({"messages":[{"role":"user","content":{"type":"text","text":format!("{} {}",text,params["arguments"]["docId"].as_str().unwrap_or(""))}}]}),
            )
        }
        _ => return error(id, -32601, "method not found"),
    };
    match result {
        Ok(v) => {
            let failed = v["isError"] == true;
            let mut response = Json(json!({"jsonrpc":"2.0","id":id,"result":v})).into_response();
            if failed {
                response.extensions_mut().insert(McpError);
            }
            response
        }
        Err(e) => error(id, -32602, &e),
    }
}
