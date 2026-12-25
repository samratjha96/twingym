use axum::Router;
use std::sync::Arc;
use twingym_core::{ResourceSpec, Twin, World};

pub struct SlackTwin;

impl Twin for SlackTwin {
    fn name(&self) -> &'static str {
        "slack"
    }

    fn label(&self) -> &'static str {
        "Slack Web API"
    }

    fn mount(&self) -> &'static str {
        "/slack"
    }

    fn hosts(&self) -> &'static [&'static str] {
        &["slack.com", "api.slack.com"]
    }

    fn resources(&self) -> Vec<ResourceSpec> {
        vec![]
    }

    fn router(&self, _world: Arc<World>) -> Router {
        Router::new()
    }
}
