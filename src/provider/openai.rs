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

pub struct OpenAiCompatProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
}

impl OpenAiCompatProvider {
    pub fn new(cfg: &ProviderConfig) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::new(),
            base_url: cfg
                .base_url
                .clone()
                .unwrap_or_else(|| "https://api.openai.com/v1".into())
                .trim_end_matches('/')
                .to_string(),
            // Local endpoints like Ollama don't require a key
            api_key: super::api_key(cfg, "OPENAI_API_KEY").unwrap_or_default(),
            model: cfg.model.clone(),
            max_tokens: cfg.max_tokens,
        })
    }
}

/// Convert our block-based history into OpenAI chat messages.
fn serialize_messages(system: &str, messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    if !system.is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for m in messages {
        match m.role {
            Role::User => {
                // Tool results become individual `tool` role messages;
                // plain text becomes a `user` message.
                let mut text = String::new();
                for b in &m.content {
                    match b {
                        ContentBlock::Text { text: t } => text.push_str(t),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            let content = if *is_error {
                                format!("ERROR: {content}")
                            } else {
                                content.clone()
                            };
                            out.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": content,
                            }));
                        }
                        ContentBlock::ToolUse { .. } => {}
                    }
                }
                if !text.is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let mut text = String::new();
                let mut tool_calls = Vec::new();
                for b in &m.content {
                    match b {
                        ContentBlock::Text { text: t } => text.push_str(t),
                        ContentBlock::ToolUse { id, name, input } => {
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": input.to_string(),
                                },
                            }));
                        }
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
                let mut msg = json!({"role": "assistant"});
                msg["content"] = if text.is_empty() {
                    Value::Null
                } else {
                    json!(text)
                };
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = json!(tool_calls);
                }
                out.push(msg);
            }
        }
    }
    out
}

#[async_trait]
impl Provider for OpenAiCompatProvider {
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
            "stream": true,
            "max_completion_tokens": self.max_tokens,
            "messages": serialize_messages(system, messages),
        });
        if !tools.is_empty() {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        },
                    })
                })
                .collect();
            body["tools"] = json!(tools);
        }

        let mut req = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .json(&body);
        if !self.api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.api_key));
        }
        let response = req.send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("OpenAI-compatible API error {status}: {text}");
        }

        let (tx, rx) = mpsc::channel::<StreamEvent>(64);
        tokio::spawn(async move {
            let mut parser = SseParser::new();
            let mut stop_reason = StopReason::Other;
            let mut current_tool_index: Option<u64> = None;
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
                    if data == "[DONE]" {
                        break 'outer;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&data) else {
                        continue;
                    };
                    let choice = &v["choices"][0];

                    if let Some(reason) = choice["finish_reason"].as_str() {
                        stop_reason = match reason {
                            "stop" => StopReason::EndTurn,
                            "tool_calls" => StopReason::ToolUse,
                            "length" => StopReason::MaxTokens,
                            _ => stop_reason,
                        };
                    }

                    let delta = &choice["delta"];
                    if let Some(t) = delta["content"].as_str() {
                        if !t.is_empty()
                            && tx.send(StreamEvent::TextDelta(t.to_string())).await.is_err()
                        {
                            break 'outer;
                        }
                    }
                    if let Some(calls) = delta["tool_calls"].as_array() {
                        for call in calls {
                            let index = call["index"].as_u64().unwrap_or(0);
                            if current_tool_index != Some(index) {
                                current_tool_index = Some(index);
                                let ev = StreamEvent::ToolUseStart {
                                    id: call["id"].as_str().unwrap_or_default().to_string(),
                                    name: call["function"]["name"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .to_string(),
                                };
                                if tx.send(ev).await.is_err() {
                                    break 'outer;
                                }
                            }
                            if let Some(args) = call["function"]["arguments"].as_str() {
                                if !args.is_empty()
                                    && tx
                                        .send(StreamEvent::ToolUseInputDelta(args.to_string()))
                                        .await
                                        .is_err()
                                {
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
            }
            let _ = tx.send(StreamEvent::StopTurn(stop_reason)).await;
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}
