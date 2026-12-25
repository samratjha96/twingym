//! TwinGym agent control plane: a stateless MCP 2026-07-28 server (stdio + Streamable HTTP)
//! over the `/_twin/*` API and the embedded Web Console.
//!
//! Nothing in this crate may write to stdout except JSON-RPC replies; use
//! `eprintln!` for diagnostics.

mod console;
mod diff;
mod tools;

use anyhow::Result;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

pub use console::console_router;
pub use tools::Control;

pub const PROTOCOL_VERSION: &str = "2026-07-28";
const PROTOCOL_VERSION_META_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const SERVER_INFO_META_KEY: &str = "io.modelcontextprotocol/serverInfo";
const UNSUPPORTED_PROTOCOL_VERSION_CODE: i64 = -32022;

const SERVER_INSTRUCTIONS: &str = "Control a local TwinGym world: inspect state and the request log, \
reset or seed fixtures, snapshot and restore, advance the clock, inject chaos, check invariants, \
register loopback webhooks, inspect webhook deliveries, and save or load .pod files.";

/// Run the MCP 2026-07-28 server on stdin/stdout until stdin closes.
pub async fn run_stdio_mcp(base_url: &str, admin_token: Option<String>) -> Result<()> {
    let control = Control::new(base_url, admin_token)?;
    let reader = tokio::io::BufReader::new(tokio::io::stdin());
    serve(reader, tokio::io::stdout(), control).await
}

/// Serve newline-delimited JSON-RPC 2.0 from `reader` to `writer`.
pub async fn serve<R, W>(reader: R, mut writer: W, mut control: Control) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Some(reply) = handle_line(&line, &mut control).await else {
            continue;
        };
        let mut out = serde_json::to_vec(&reply)?;
        out.push(b'\n');
        writer.write_all(&out).await?;
        writer.flush().await?;
    }
    Ok(())
}

#[derive(Clone)]
struct HttpMcpState {
    control: Arc<Mutex<Control>>,
    admin_token: Option<String>,
}

/// Stateless Streamable HTTP MCP 2026-07-28 endpoint mounted at `POST /_twin/mcp`.
pub fn mcp_http_router(base_url: String, admin_token: Option<String>) -> Router {
    let control = Control::new(&base_url, admin_token.clone())
        .expect("twingym-mcp http control client initialization");
    let state = HttpMcpState {
        control: Arc::new(Mutex::new(control)),
        admin_token: admin_token.filter(|t| !t.is_empty()),
    };
    Router::new()
        .route("/_twin/mcp", post(handle_http_mcp))
        .with_state(state)
}

async fn handle_http_mcp(
    State(state): State<HttpMcpState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if is_cross_site_browser_request(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "cross-site MCP request rejected"})),
        )
            .into_response();
    }
    if let Some(expected) = &state.admin_token {
        let provided = headers
            .get("x-twingym-admin-token")
            .and_then(|v| v.to_str().ok());
        if provided != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "missing or invalid X-TwinGym-Admin-Token"})),
            )
                .into_response();
        }
    }
    let header_version = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok());
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(error_reply(
                    Value::Null,
                    -32700,
                    &format!("parse error: {e}"),
                    None,
                )),
            )
                .into_response();
        }
    };
    let mut control = state.control.lock().await;
    match handle_message(msg, header_version, &mut control).await {
        Some(reply) => (StatusCode::OK, Json(reply)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn is_cross_site_browser_request(headers: &HeaderMap) -> bool {
    if matches!(
        headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()),
        Some("cross-site")
    ) {
        return true;
    }
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let origin_authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .map(|rest| rest.split('/').next().unwrap_or(rest));
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok());
    match (origin_authority, host) {
        (Some(orig), Some(host)) => !orig.eq_ignore_ascii_case(host),
        _ => true,
    }
}

async fn handle_line(line: &str, control: &mut Control) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error_reply(
                Value::Null,
                -32700,
                &format!("parse error: {e}"),
                None,
            ));
        }
    };
    handle_message(msg, None, control).await
}

async fn handle_message(
    msg: Value,
    header_version: Option<&str>,
    control: &mut Control,
) -> Option<Value> {
    // Validate the whole envelope before dispatch so a malformed message never runs a tool.
    let Value::Object(msg) = msg else {
        return Some(invalid(Value::Null, "expected a JSON-RPC object"));
    };
    let id = match msg.get("id") {
        None => None,
        Some(id @ (Value::String(_) | Value::Number(_))) => Some(id.clone()),
        Some(_) => return Some(invalid(Value::Null, "id must be a string or number")),
    };
    let reply_id = id.clone().unwrap_or(Value::Null);
    if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(invalid(reply_id, "jsonrpc must be \"2.0\""));
    }
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return Some(invalid(reply_id, "method must be a string"));
    };
    let params = match msg.get("params") {
        None => Value::Null,
        Some(p @ (Value::Object(_) | Value::Array(_))) => p.clone(),
        Some(_) => return Some(invalid(reply_id, "params must be an object or array")),
    };
    // Valid notifications carry no id and never get a reply.
    let id = id?;

    if let Some(requested) = requested_protocol_version(&params, header_version)
        && requested != PROTOCOL_VERSION
    {
        return Some(error_reply(
            id,
            UNSUPPORTED_PROTOCOL_VERSION_CODE,
            "Unsupported protocol version",
            Some(json!({
                "supported": [PROTOCOL_VERSION],
                "requested": requested,
            })),
        ));
    }

    let result = match method {
        "server/discover" => Ok(discover()),
        "tools/list" => Ok(json!({
            "resultType": "complete",
            "tools": tools::definitions(),
            "ttlMs": 300_000,
            "cacheScope": "public",
            "_meta": server_meta(),
        })),
        "tools/call" => call_tool(&params, control).await,
        "initialize" => Err((
            -32601,
            format!(
                "initialize is not supported; this server implements stateless MCP {PROTOCOL_VERSION} \
                 (supportedVersions: [\"{PROTOCOL_VERSION}\"]). Use server/discover or send requests \
                 directly with _meta[\"{PROTOCOL_VERSION_META_KEY}\"]."
            ),
        )),
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => error_reply(id, code, &message, None),
    })
}

fn requested_protocol_version<'a>(
    params: &'a Value,
    header_version: Option<&'a str>,
) -> Option<&'a str> {
    params
        .get("_meta")
        .and_then(|m| m.get(PROTOCOL_VERSION_META_KEY))
        .and_then(Value::as_str)
        .or(header_version)
}

fn server_meta() -> Value {
    json!({
        SERVER_INFO_META_KEY: {
            "name": "twingym",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

fn discover() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": {"tools": {"listChanged": false}},
        "_meta": server_meta(),
        "instructions": SERVER_INSTRUCTIONS,
        "ttlMs": 3_600_000,
        "cacheScope": "public",
    })
}

async fn call_tool(params: &Value, control: &mut Control) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing tool name".to_string()))?;
    if !tools::exists(name) {
        return Err((-32602, format!("unknown tool: {name}")));
    }
    // A misspelled container or explicit null must not fall back to `{}`,
    // which is a valid (and destructive) call for tools like reset_world.
    if let Some(key) = params.as_object().and_then(|o| {
        o.keys()
            .find(|k| !matches!(k.as_str(), "name" | "arguments" | "_meta"))
    }) {
        return Err((-32602, format!("unknown tools/call parameter `{key}`")));
    }
    let args = match params.get("arguments") {
        None => json!({}),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => return Err((-32602, "arguments must be an object".to_string())),
    };
    let (is_error, body) = match control.call(name, &args).await {
        Ok(v) => (false, v),
        Err(e) => (true, e),
    };
    let text = serde_json::to_string_pretty(&body).unwrap_or_default();
    let mut result = json!({
        "resultType": "complete",
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
        "_meta": server_meta(),
    });
    if body.is_object() {
        result["structuredContent"] = body;
    }
    Ok(result)
}

fn invalid(id: Value, message: &str) -> Value {
    error_reply(id, -32600, &format!("invalid request: {message}"), None)
}

fn error_reply(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message});
    if let Some(data) = data {
        err["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}
