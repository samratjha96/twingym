//! TwinGym agent control plane: a stdio MCP server over the `/_twin/*` API and
//! the embedded Web Console.
//!
//! Nothing in this crate may write to stdout except JSON-RPC replies; use
//! `eprintln!` for diagnostics.

mod console;
mod diff;
mod tools;

use anyhow::Result;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub use console::console_router;
pub use tools::Control;

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Run the MCP server on the process's stdin/stdout until stdin closes.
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

async fn handle_line(line: &str, control: &mut Control) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error_reply(
                Value::Null,
                -32700,
                &format!("parse error: {e}"),
            ));
        }
    };
    // Validate the whole envelope before dispatch so a malformed message never
    // runs a tool. An unusable id is answered with a null id.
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

    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools::definitions()})),
        "tools/call" => call_tool(&params, control).await,
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => error_reply(id, code, &message),
    })
}

fn initialize(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested
        .filter(|v| PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "twingym", "version": env!("CARGO_PKG_VERSION")},
        "instructions": "Control a local TwinGym world: inspect state and the request log, \
            reset or seed fixtures, snapshot and restore, advance the clock, inject chaos, \
            check invariants, and save or load .pod files.",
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
    Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
}

fn invalid(id: Value, message: &str) -> Value {
    error_reply(id, -32600, &format!("invalid request: {message}"))
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}
