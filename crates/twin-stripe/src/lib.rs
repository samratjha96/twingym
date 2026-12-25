use axum::{routing::get, Json, Router};
use serde_json::json;
use std::sync::Arc;
use twingym_core::{ResourceSpec, Twin, World};

pub struct StripeTwin;

impl Twin for StripeTwin {
    fn name(&self) -> &'static str {
        "stripe"
    }
    fn label(&self) -> &'static str {
        "Stripe"
    }
    fn mount(&self) -> &'static str {
        "/"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.stripe.com"]
    }
    fn resources(&self) -> Vec<ResourceSpec> {
        vec![ResourceSpec {
            table: "stripe_customers".to_string(),
            prefix: "cus".to_string(),
            label: "Customers".to_string(),
            extra_columns_sql: String::new(),
        }]
    }
    fn router(&self, _world: Arc<World>) -> Router {
        Router::new().route("/v1/health", get(|| async { Json(json!({"service": "stripe"})) }))
    }
}
