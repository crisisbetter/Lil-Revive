//! AI provider layer. A provider only has to hold a tool-using conversation; the
//! tools, the redaction and every limit live in [`agent`], so providers (Claude
//! today, a local model later) are interchangeable and equally constrained.

pub mod agent;
pub mod claude;

use anyhow::Result;
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the input object.
    pub schema: Value,
}

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Debug)]
pub struct ToolReply {
    pub id: String,
    pub content: String,
    pub is_error: bool,
}

pub enum Input {
    Text(String),
    ToolResults(Vec<ToolReply>),
}

/// One model turn. No tool calls means the model has finished.
#[derive(Debug, Default)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<ToolCall>,
}

pub trait AiProvider: Send + Sync {
    /// Shown to the owner when asking whether data may be sent.
    fn describe(&self) -> String;
    fn start(&self, system: &str, tools: &[ToolSpec]) -> Result<Box<dyn AiSession>>;
}

/// Owns its native, append-only history, because some models require earlier
/// turns to be sent back exactly as they were received.
pub trait AiSession {
    fn step(&mut self, input: Input) -> Result<Turn>;
}
