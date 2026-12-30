//! Local prompt changes travel on real inputs and completed tool batches.
use async_trait::async_trait;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    Turn,
    Step,
    Compact,
}

pub struct ContextUpdate {
    pub system: String,
    pub state: Value,
    pub reminder: String,
    pub activation: String,
}

#[async_trait]
pub trait ContextProvider: Send + Sync {
    fn restore(&self, _state: &Value) {}
    fn stored_system<'a>(&self, _state: &'a Value) -> Option<&'a str> {
        None
    }
    async fn refresh(&self, previous: Option<&Value>, at: Boundary) -> ContextUpdate;
}
