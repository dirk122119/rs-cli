use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::sse::SseParser;
use super::types::*;
use super::Provider;
use crate::config::ProviderConfig;

pub struct AnthropicProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
}

impl AnthropicProvider {
    pub fn new(cfg: &ProviderConfig) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::new(),
            base_url: cfg
                .base_url
                .clone()
                .unwrap_or_else(|| "https://api.anthropic.com".into()),
            api_key: super::api_key(cfg, "ANTHROPIC_API_KEY")?,
            model: cfg.model.clone(),
            max_tokens: cfg.max_tokens,
        })
    }
}

fn serialize_messages(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let content: Vec<Value> = m
                .content
                .iter()
                .map(|b| match b {
                    ContentBlock::Text { text } => json!({"type": "text", "text": text}),
                    ContentBlock::ToolUse { id, name, input } => {
                        json!({"type": "tool_use", "id": id, "name": name, "input": input})
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => json!({
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": content,
                        "is_error": is_error,
                    }),
                })
                .collect();
            json!({"role": role, "content": content})
        })
        .collect()
}

/// Maps one Anthropic SSE data payload to zero/one stream event.
/// Returns Err(reason) when a terminal stop reason is seen.
fn map_event(v: &Value, stop_reason: &mut StopReason) -> Option<StreamEvent> {
    match v["type"].as_str().unwrap_or("") {
        "content_block_start" => {
            let block = &v["content_block"];
            if block["type"] == "tool_use" {
                return Some(StreamEvent::ToolUseStart {
                    id: block["id"].as_str().unwrap_or_default().to_string(),
                    name: block["name"].as_str().unwrap_or_default().to_string(),
                });
            }
            None
        }
        "content_block_delta" => {
            let delta = &v["delta"];
            match delta["type"].as_str().unwrap_or("") {
                "text_delta" => delta["text"]
                    .as_str()
                    .map(|t| StreamEvent::TextDelta(t.to_string())),
                "input_json_delta" => delta["partial_json"]
                    .as_str()
                    .map(|t| StreamEvent::ToolUseInputDelta(t.to_string())),
                _ => None,
            }
        }
        "message_delta" => {
            *stop_reason = match v["delta"]["stop_reason"].as_str().unwrap_or("") {
                "end_turn" | "stop_sequence" => StopReason::EndTurn,
                "tool_use" => StopReason::ToolUse,
                "max_tokens" => StopReason::MaxTokens,
                _ => *stop_reason,
            };
            None
        }
        "error" => {
            let msg = v["error"]["message"]
                .as_str()
                .unwrap_or("unknown stream error")
                .to_string();
            Some(StreamEvent::Error(msg))
        }
        _ => None,
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn model(&self) -> &str {
        &self.model
    }

    async fn stream_chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[ToolDef],
    ) -> Result<BoxStream<'static, StreamEvent>> {
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "stream": true,
            "messages": serialize_messages(messages),
        });
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        if !tools.is_empty() {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.input_schema,
                    })
                })
                .collect();
            body["tools"] = json!(tools);
        }

        let response = self
            .client
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Anthropic API error {status}: {text}");
        }

        let (tx, rx) = mpsc::channel::<StreamEvent>(64);
        tokio::spawn(async move {
            let mut parser = SseParser::new();
            let mut stop_reason = StopReason::Other;
            let mut bytes = response.bytes_stream();
            'outer: while let Some(chunk) = bytes.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(StreamEvent::Error(e.to_string())).await;
                        break;
                    }
                };
                for data in parser.push(&chunk) {
                    let Ok(v) = serde_json::from_str::<Value>(&data) else {
                        continue;
                    };
                    if let Some(ev) = map_event(&v, &mut stop_reason) {
                        let is_err = matches!(ev, StreamEvent::Error(_));
                        if tx.send(ev).await.is_err() || is_err {
                            break 'outer;
                        }
                    }
                }
            }
            let _ = tx.send(StreamEvent::StopTurn(stop_reason)).await;
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}
