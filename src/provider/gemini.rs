use std::collections::HashMap;

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::sse::SseParser;
use super::types::*;
use super::Provider;
use crate::config::ProviderConfig;

pub struct GeminiProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
}

impl GeminiProvider {
    pub fn new(cfg: &ProviderConfig) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::new(),
            base_url: cfg
                .base_url
                .clone()
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".into())
                .trim_end_matches('/')
                .to_string(),
            api_key: super::api_key(cfg, "GEMINI_API_KEY")?,
            model: cfg.model.clone(),
            max_tokens: cfg.max_tokens,
        })
    }
}

/// Gemini's function parameters are a restricted OpenAPI 3.0 schema subset:
/// it rejects `$ref`/`$defs` (no schema references) and keywords like
/// `additionalProperties`, `oneOf`, `allOf`, `not`. MCP servers commonly emit
/// full JSON Schema (schemars, zod-to-json-schema, ...), so we inline `$ref`
/// against `$defs`/`definitions` and drop unsupported keywords before
/// sending the schema to Gemini.
fn sanitize_schema(schema: &Value) -> Value {
    let mut defs = Map::new();
    if let Some(d) = schema.get("$defs").and_then(Value::as_object) {
        defs.extend(d.clone());
    }
    if let Some(d) = schema.get("definitions").and_then(Value::as_object) {
        defs.extend(d.clone());
    }
    clean_schema(schema, &defs, 0)
}

const UNSUPPORTED_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "$comment",
    "$defs",
    "definitions",
    "additionalProperties",
    "unevaluatedProperties",
    "patternProperties",
    "oneOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
    "const",
    "prefixItems",
];

fn clean_schema(value: &Value, defs: &Map<String, Value>, depth: u8) -> Value {
    let Value::Object(map) = value else {
        return value.clone();
    };
    if let Some(r) = map.get("$ref").and_then(Value::as_str) {
        if depth < 16 {
            if let Some(target) = r.rsplit('/').next().and_then(|name| defs.get(name)) {
                return clean_schema(target, defs, depth + 1);
            }
        }
        // Unresolvable or too-deep $ref: fall back to an unconstrained schema
        // rather than sending a field Gemini will reject outright.
        return json!({});
    }
    let mut out = Map::new();
    for (k, v) in map {
        if UNSUPPORTED_KEYS.contains(&k.as_str()) {
            continue;
        }
        let cleaned = match k.as_str() {
            "properties" => v.as_object().map_or_else(
                || v.clone(),
                |props| {
                    Value::Object(
                        props
                            .iter()
                            .map(|(pk, pv)| (pk.clone(), clean_schema(pv, defs, depth)))
                            .collect(),
                    )
                },
            ),
            "items" => clean_schema(v, defs, depth),
            "anyOf" => v.as_array().map_or_else(
                || v.clone(),
                |items| {
                    Value::Array(items.iter().map(|it| clean_schema(it, defs, depth)).collect())
                },
            ),
            _ => v.clone(),
        };
        out.insert(k.clone(), cleaned);
    }
    Value::Object(out)
}

/// Gemini has no tool_use_id concept; function responses are matched to
/// calls by name. We track the id -> name mapping assigned when we
/// synthesized ids for incoming function calls, so the reverse translation
/// back into a request body stays consistent.
fn serialize_messages(messages: &[Message]) -> Vec<Value> {
    let mut id_to_name: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for m in messages {
        let role = match m.role {
            Role::User => "user",
            Role::Assistant => "model",
        };
        let mut parts = Vec::new();
        for b in &m.content {
            match b {
                ContentBlock::Text { text } => {
                    if !text.is_empty() {
                        parts.push(json!({"text": text}));
                    }
                }
                ContentBlock::ToolUse { id, name, input } => {
                    id_to_name.insert(id.clone(), name.clone());
                    parts.push(json!({
                        "functionCall": {"name": name, "args": input},
                    }));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    let name = id_to_name
                        .get(tool_use_id)
                        .cloned()
                        .unwrap_or_else(|| tool_use_id.clone());
                    let response = if *is_error {
                        json!({"error": content})
                    } else {
                        json!({"content": content})
                    };
                    parts.push(json!({
                        "functionResponse": {"name": name, "response": response},
                    }));
                }
            }
        }
        if !parts.is_empty() {
            out.push(json!({"role": role, "parts": parts}));
        }
    }
    out
}

#[async_trait]
impl Provider for GeminiProvider {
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
            "contents": serialize_messages(messages),
            "generationConfig": {"maxOutputTokens": self.max_tokens},
        });
        if !system.is_empty() {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        if !tools.is_empty() {
            let declarations: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": sanitize_schema(&t.input_schema),
                    })
                })
                .collect();
            body["tools"] = json!([{"functionDeclarations": declarations}]);
        }

        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            self.base_url, self.model
        );
        let response = self
            .client
            .post(url)
            .header("x-goog-api-key", &self.api_key)
            .json(&body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Gemini API error {status}: {text}");
        }

        let (tx, rx) = mpsc::channel::<StreamEvent>(64);
        tokio::spawn(async move {
            let mut parser = SseParser::new();
            let mut stop_reason = StopReason::Other;
            let mut saw_tool_call = false;
            let mut next_call_id: u64 = 0;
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

                    if let Some(reason) = v["promptFeedback"]["blockReason"].as_str() {
                        let _ = tx
                            .send(StreamEvent::Error(format!("prompt blocked: {reason}")))
                            .await;
                        break 'outer;
                    }

                    let candidate = &v["candidates"][0];
                    if let Some(parts) = candidate["content"]["parts"].as_array() {
                        for part in parts {
                            if let Some(t) = part["text"].as_str() {
                                if !t.is_empty()
                                    && tx.send(StreamEvent::TextDelta(t.to_string())).await.is_err()
                                {
                                    break 'outer;
                                }
                            }
                            if part.get("functionCall").is_some() {
                                saw_tool_call = true;
                                let id = format!("call_{next_call_id}");
                                next_call_id += 1;
                                let name = part["functionCall"]["name"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string();
                                let args = part["functionCall"]["args"].clone();
                                if tx
                                    .send(StreamEvent::ToolUseStart { id, name })
                                    .await
                                    .is_err()
                                {
                                    break 'outer;
                                }
                                if tx
                                    .send(StreamEvent::ToolUseInputDelta(args.to_string()))
                                    .await
                                    .is_err()
                                {
                                    break 'outer;
                                }
                            }
                        }
                    }

                    if let Some(reason) = candidate["finishReason"].as_str() {
                        stop_reason = match reason {
                            "STOP" => StopReason::EndTurn,
                            "MAX_TOKENS" => StopReason::MaxTokens,
                            _ => stop_reason,
                        };
                    }
                }
            }
            // Gemini reports finishReason "STOP" even when the turn ended in
            // a function call, so the presence of a call always wins.
            if saw_tool_call {
                stop_reason = StopReason::ToolUse;
            }
            let _ = tx.send(StreamEvent::StopTurn(stop_reason)).await;
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inlines_refs_and_strips_unsupported_keywords() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "person": {"$ref": "#/$defs/Person"},
                "tag": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            },
            "additionalProperties": false,
            "$defs": {
                "Person": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                    "additionalProperties": false,
                },
            },
        });

        let cleaned = sanitize_schema(&schema);

        assert!(cleaned.get("$schema").is_none());
        assert!(cleaned.get("$defs").is_none());
        assert!(cleaned.get("additionalProperties").is_none());
        let person = &cleaned["properties"]["person"];
        assert_eq!(person["type"], "object");
        assert!(person.get("additionalProperties").is_none());
        assert_eq!(person["properties"]["name"]["type"], "string");
        assert_eq!(cleaned["properties"]["tag"]["anyOf"][0]["type"], "string");
    }

    #[test]
    fn unresolvable_ref_falls_back_to_permissive_schema() {
        let schema = json!({"$ref": "#/$defs/Missing"});
        assert_eq!(sanitize_schema(&schema), json!({}));
    }
}
