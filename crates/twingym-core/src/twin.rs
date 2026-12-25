use crate::error::CoreError;
use crate::world::World;
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSpec {
    pub table: String,
    pub prefix: String,
    pub label: String,
    #[serde(default)]
    pub extra_columns_sql: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvariantSpec {
    pub name: String,
    pub description: String,
    pub sql: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvariantResult {
    pub name: String,
    pub description: String,
    pub passed: bool,
    pub offending_rows: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParityCheck {
    pub name: String,
    pub passed: bool,
    pub status_twin: u16,
    pub status_live: Option<u16>,
    pub diff: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParityReport {
    pub service: String,
    pub mode: String,
    pub passed: usize,
    pub total: usize,
    pub checks: Vec<ParityCheck>,
}

pub trait Twin: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn mount(&self) -> &'static str;
    fn hosts(&self) -> &'static [&'static str];
    fn resources(&self) -> Vec<ResourceSpec>;
    fn invariants(&self) -> Vec<InvariantSpec> {
        Vec::new()
    }
    fn fixtures(&self) -> Vec<&'static str> {
        Vec::new()
    }
    fn chaos_operations(&self) -> Vec<&'static str> {
        Vec::new()
    }
    fn on_clock_advance(
        &self,
        _world: &World,
        _prev_time: i64,
        _new_time: i64,
    ) -> Result<(), CoreError> {
        Ok(())
    }
    fn seed_fixture(&self, _world: &World, fixture: &str) -> Result<Value, CoreError> {
        Err(CoreError::InvalidArgument(format!(
            "unknown fixture '{fixture}' for service '{}'",
            self.name()
        )))
    }
    fn router(&self, world: Arc<World>) -> Router;

    fn describe(&self) -> Value {
        serde_json::json!({
            "name": self.name(),
            "label": self.label(),
            "mount": self.mount(),
            "hosts": self.hosts(),
            "resources": self.resources(),
            "fixtures": self.fixtures(),
            "chaos_operations": self.chaos_operations(),
            "invariants": self.invariants().iter().map(|i| serde_json::json!({
                "name": i.name,
                "description": i.description,
            })).collect::<Vec<_>>(),
        })
    }
}
