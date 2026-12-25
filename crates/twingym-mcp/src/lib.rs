use anyhow::Result;
use axum::{response::Html, routing::get, Router};

pub async fn run_stdio_mcp(_base_url: &str, _admin_token: Option<String>) -> Result<()> {
    anyhow::bail!("twingym mcp server not yet implemented")
}

pub fn console_router() -> Router {
    Router::new().route(
        "/",
        get(|| async { Html("<h1>TwinGym Console</h1><p>API control plane at /_twin/health</p>") }),
    )
}
