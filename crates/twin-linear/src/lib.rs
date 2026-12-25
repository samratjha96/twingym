use axum::{routing::get, Json, Router};
use serde_json::json;
use std::sync::Arc;
use twingym_core::{ResourceSpec, Twin, World};

pub struct LinearTwin;

impl Twin for LinearTwin {
    fn name(&self) -> &'static str {
        "linear"
    }
    fn label(&self) -> &'static str {
        "Linear"
    }
    fn mount(&self) -> &'static str {
        "/linear"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.linear.app"]
    }
    fn resources(&self) -> Vec<ResourceSpec> {
        vec![ResourceSpec {
            table: "linear_issues".to_string(),
            prefix: "lin".to_string(),
            label: "Issues".to_string(),
            extra_columns_sql: String::new(),
        }]
    }
    fn router(&self, _world: Arc<World>) -> Router {
        Router::new().route("/health", get(|| async { Json(json!({"service": "linear"})) }))
    }
}
