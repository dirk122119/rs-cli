pub mod anthropic;
pub mod gemini;
pub mod openai;
mod sse;
pub mod types;

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;

use crate::config::{ProviderConfig, ProviderKind};
use types::{Message, StreamEvent, ToolDef};

#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream_chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<BoxStream<'static, StreamEvent>>;

    fn model(&self) -> &str;
}

pub fn build_provider(cfg: &ProviderConfig) -> Result<Box<dyn Provider>> {
    match cfg.kind {
        ProviderKind::Anthropic => Ok(Box::new(anthropic::AnthropicProvider::new(cfg)?)),
        ProviderKind::OpenaiCompat => Ok(Box::new(openai::OpenAiCompatProvider::new(cfg)?)),
        ProviderKind::Gemini => Ok(Box::new(gemini::GeminiProvider::new(cfg)?)),
    }
}

fn api_key(cfg: &ProviderConfig, default_env: &str) -> Result<String> {
    let env_name = cfg.api_key_env.as_deref().unwrap_or(default_env);
    std::env::var(env_name)
        .map_err(|_| anyhow::anyhow!("environment variable {env_name} is not set"))
}
