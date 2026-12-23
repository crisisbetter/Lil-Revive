//! Claude through the official Anthropic SDK.
use super::*;
use anthropic::{
    types::beta::messages::{
        BetaCacheControl, BetaContentBlock, BetaContentBlockParam, BetaEffortLevel, BetaFallbacksParam, BetaMessageParam, BetaOutputConfig, BetaStopReason, BetaTool,
        BetaToolInputSchema, BetaToolResultBlockParam, MessageCreateParams,
    },
    ApiErrorKind, CallError, Client,
};
use anyhow::{anyhow, bail};
use std::sync::Arc;

pub const DEFAULT_MODEL: &str = "claude-opus-5-6";

pub struct Claude {
    client: Client,
    model: String,
    rt: Arc<tokio::runtime::Runtime>,
}

impl Claude {
    pub fn new(key: &str, model: Option<String>) -> Result<Self> {
        Self::with_client(Client::new(key)?, model)
    }
    pub fn with_client(client: Client, model: Option<String>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        Ok(Claude { client, model: model.filter(|m| !m.is_empty()).unwrap_or_else(|| DEFAULT_MODEL.into()), rt: Arc::new(rt) })
    }
}

impl AiProvider for Claude {
    fn describe(&self) -> String {
        format!("Anthropic ({})", self.model)
    }
    fn start(&self, system: &str, tools: &[ToolSpec]) -> Result<Box<dyn AiSession>> {
        let mut p = MessageCreateParams::new(self.model.as_str(), Vec::<BetaMessageParam>::new(), 16000)
            .system(system)
            .output_config(BetaOutputConfig::new().effort(BetaEffortLevel::Medium))
            .cache_control(BetaCacheControl::ephemeral())
            // If a safety classifier declines, another Claude model answers instead.
            .add_beta("server-side-fallback-2026-07-01")
            .fallbacks(BetaFallbacksParam::Default);
        for t in tools {
            p = p.add_tool(BetaTool::new(t.name, BetaToolInputSchema::try_from(t.schema.clone())?).description(t.description));
        }
        Ok(Box::new(ClaudeSession { client: self.client.clone(), rt: self.rt.clone(), params: p }))
    }
}

struct ClaudeSession {
    client: Client,
    rt: Arc<tokio::runtime::Runtime>,
    params: MessageCreateParams,
}

impl AiSession for ClaudeSession {
    fn step(&mut self, input: Input) -> Result<Turn> {
        let msg = match input {
            Input::Text(t) => BetaMessageParam::user(t),
            Input::ToolResults(v) => BetaMessageParam::user(
                v.into_iter().map(|r| BetaContentBlockParam::from(BetaToolResultBlockParam::new(r.id).content(r.content).is_error(r.is_error))).collect::<Vec<_>>(),
            ),
        };
        self.params = self.params.clone().add_message(msg);
        let reply = self.rt.block_on(async { self.client.beta().messages().create(&self.params).await });
        let mut reply = reply.map_err(|e| match e {
            CallError::Api(e) if e.kind() == ApiErrorKind::Authentication => anyhow!("Anthropic rejected the API key"),
            CallError::Api(e) if e.kind() == ApiErrorKind::RateLimit => anyhow!("the Anthropic rate limit was reached"),
            CallError::Timeout(_) => anyhow!("Anthropic did not answer in time"),
            e => anyhow!("the request to Anthropic failed: {e}"),
        })?;
        // Reasoning and tool calls before a fallback marker came from the model that declined.
        if let Some(cut) = reply.content.iter().rposition(|b| b.kind() == "fallback") {
            let mut i = 0;
            reply.content.retain(|b| {
                i += 1;
                i > cut || !matches!(b, BetaContentBlock::Thinking(_) | BetaContentBlock::RedactedThinking(_) | BetaContentBlock::ToolUse(_))
            });
        }
        reply.content.retain(|b| !matches!(b, BetaContentBlock::Text(t) if t.text.is_empty()));
        let mut turn = Turn { text: reply.text().to_string(), calls: vec![] };
        match &reply.stop_reason {
            Some(BetaStopReason::ToolUse) => {
                turn.calls = reply.tool_uses().map(|c| Ok(ToolCall { id: c.id.clone(), name: c.name.clone(), input: c.parse_input()? })).collect::<Result<_>>()?;
            }
            Some(BetaStopReason::EndTurn) => {}
            Some(BetaStopReason::Refusal) => bail!("the AI declined this request"),
            // A tool call may be incomplete here, so none is run.
            other => bail!("the AI stopped early ({other:?})"),
        }
        self.params = self.params.clone().add_message(reply);
        Ok(turn)
    }
}
