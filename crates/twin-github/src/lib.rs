use axum::{routing::get, Json, Router};
use serde_json::json;
use std::sync::Arc;
use twingym_core::{ResourceSpec, Twin, World};

pub struct GitHubTwin;

impl Twin for GitHubTwin {
    fn name(&self) -> &'static str {
        "github"
    }
    fn label(&self) -> &'static str {
        "GitHub"
    }
    fn mount(&self) -> &'static str {
        "/github"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.github.com"]
    }
    fn resources(&self) -> Vec<ResourceSpec> {
        vec![ResourceSpec {
            table: "github_issues".to_string(),
            prefix: "ghi".to_string(),
            label: "Issues".to_string(),
            extra_columns_sql: String::new(),
        }]
    }
    fn router(&self, _world: Arc<World>) -> Router {
        Router::new().route("/health", get(|| async { Json(json!({"service": "github"})) }))
    }
}
