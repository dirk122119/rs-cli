use anyhow::Result;
use futures::future::join_all;
use futures::StreamExt;
use serde_json::Value;

use crate::mcp::McpManager;
use crate::provider::types::*;
use crate::provider::Provider;
use crate::skills::{SkillSet, READ_SKILL_TOOL};

/// UI callbacks emitted while a turn is running.
pub enum AgentEvent<'a> {
    TextDelta(&'a str),
    ToolCallStart { name: &'a str, input: &'a Value },
    ToolCallEnd {
        name: &'a str,
        is_error: bool,
        output_len: usize,
    },
    Warning(String),
}

/// Return false to deny the tool call.
pub type ApproveFn<'a> = dyn FnMut(&str, &Value) -> bool + 'a;

pub struct Agent {
    provider: Box<dyn Provider>,
    mcp: McpManager,
    skills: SkillSet,
    system_prompt: String,
    tools: Vec<ToolDef>,
    history: Vec<Message>,
    max_history_chars: usize,
}

#[derive(Debug, Default)]
struct PendingTool {
    id: String,
    name: String,
    input_json: String,
}

impl Agent {
    pub fn new(
        provider: Box<dyn Provider>,
        mcp: McpManager,
        skills: SkillSet,
        max_history_chars: usize,
    ) -> Self {
        let mut system_prompt = format!(
            "You are rs-cli, a helpful agent running in a terminal. \
             Today's date: {}. Be concise; you are talking to an expert. \
             Use the available tools when they help answer the user's request.",
            chrono_date()
        );
        system_prompt.push_str(&skills.system_prompt_section());

        let mut tools: Vec<ToolDef> = Vec::new();
        if !skills.is_empty() {
            tools.push(skills.read_skill_tool_def());
        }
        tools.extend(mcp.tools().iter().cloned());

        Self {
            provider,
            mcp,
            skills,
            system_prompt,
            tools,
            history: Vec::new(),
            max_history_chars,
        }
    }

    pub fn tools(&self) -> &[ToolDef] {
        &self.tools
    }

    pub fn skills(&self) -> &SkillSet {
        &self.skills
    }

    pub fn model(&self) -> &str {
        self.provider.model()
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    pub async fn shutdown(self) {
        self.mcp.shutdown().await;
    }

    /// Runs one user turn: streams the reply, executes tool calls, and loops
    /// until the model ends its turn.
    pub async fn run_turn(
        &mut self,
        user_input: String,
        ui: &mut dyn FnMut(AgentEvent),
        approve: &mut ApproveFn<'_>,
    ) -> Result<()> {
        self.history.push(Message::user_text(user_input));
        self.trim_history();

        loop {
            let mut stream = self
                .provider
                .stream_chat(&self.system_prompt, &self.history, &self.tools)
                .await?;

            let mut text = String::new();
            let mut pending: Vec<PendingTool> = Vec::new();
            let mut stop_reason = StopReason::Other;

            while let Some(event) = stream.next().await {
                match event {
                    StreamEvent::TextDelta(t) => {
                        ui(AgentEvent::TextDelta(&t));
                        text.push_str(&t);
                    }
                    StreamEvent::ToolUseStart { id, name } => {
                        pending.push(PendingTool {
                            id,
                            name,
                            input_json: String::new(),
                        });
                    }
                    StreamEvent::ToolUseInputDelta(fragment) => {
                        if let Some(last) = pending.last_mut() {
                            last.input_json.push_str(&fragment);
                        }
                    }
                    StreamEvent::StopTurn(reason) => {
                        stop_reason = reason;
                    }
                    StreamEvent::Error(msg) => {
                        anyhow::bail!("stream error: {msg}");
                    }
                }
            }

            // Record the assistant message
            let mut blocks: Vec<ContentBlock> = Vec::new();
            if !text.is_empty() {
                blocks.push(ContentBlock::Text { text });
            }
            let mut calls: Vec<(String, String, Value)> = Vec::new();
            for p in &pending {
                let input: Value = if p.input_json.trim().is_empty() {
                    Value::Object(Default::default())
                } else {
                    match serde_json::from_str(&p.input_json) {
                        Ok(v) => v,
                        Err(e) => {
                            ui(AgentEvent::Warning(format!(
                                "tool {}: invalid arguments JSON: {e}",
                                p.name
                            )));
                            Value::Object(Default::default())
                        }
                    }
                };
                blocks.push(ContentBlock::ToolUse {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    input: input.clone(),
                });
                calls.push((p.id.clone(), p.name.clone(), input));
            }
            if !blocks.is_empty() {
                self.history.push(Message {
                    role: Role::Assistant,
                    content: blocks,
                });
            }

            if calls.is_empty() || stop_reason != StopReason::ToolUse {
                if stop_reason == StopReason::MaxTokens {
                    ui(AgentEvent::Warning(
                        "response was cut off (max_tokens reached)".into(),
                    ));
                }
                return Ok(());
            }

            // Execute tool calls (approval is sequential, execution is parallel)
            let mut approved: Vec<(String, String, Value)> = Vec::new();
            let mut results: Vec<ContentBlock> = Vec::new();
            for (id, name, input) in calls {
                ui(AgentEvent::ToolCallStart {
                    name: &name,
                    input: &input,
                });
                if approve(&name, &input) {
                    approved.push((id, name, input));
                } else {
                    results.push(ContentBlock::ToolResult {
                        tool_use_id: id,
                        content: "User denied this tool call.".into(),
                        is_error: true,
                    });
                }
            }

            let this: &Agent = self;
            let executed = join_all(approved.into_iter().map(|(id, name, input)| async move {
                let (output, is_error) = this.execute_tool(&name, input).await;
                (id, name, output, is_error)
            }))
            .await;

            for (id, name, output, is_error) in executed {
                ui(AgentEvent::ToolCallEnd {
                    name: &name,
                    is_error,
                    output_len: output.len(),
                });
                results.push(ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: output,
                    is_error,
                });
            }

            self.history.push(Message {
                role: Role::User,
                content: results,
            });
            self.trim_history();
        }
    }

    async fn execute_tool(&self, name: &str, input: Value) -> (String, bool) {
        if name == READ_SKILL_TOOL {
            let skill_name = input["name"].as_str().unwrap_or_default();
            return match self.skills.read_skill(skill_name) {
                Ok(content) => (content, false),
                Err(e) => (format!("{e:#}"), true),
            };
        }
        if self.mcp.owns_tool(name) {
            return match self.mcp.call_tool(name, input).await {
                Ok((output, is_error)) => (output, is_error),
                Err(e) => (format!("tool call failed: {e:#}"), true),
            };
        }
        (format!("unknown tool: {name}"), true)
    }

    /// Drops oldest turns when history exceeds the char budget. Always cuts at
    /// a plain user-text boundary so tool_use/tool_result pairs stay intact.
    fn trim_history(&mut self) {
        let total: usize = self.history.iter().map(Message::approx_chars).sum();
        if total <= self.max_history_chars {
            return;
        }
        let mut running = total;
        let mut cut = 0;
        for (i, msg) in self.history.iter().enumerate() {
            if running <= self.max_history_chars {
                break;
            }
            // Candidate cut point: a user message with only text blocks
            let is_plain_user = msg.role == Role::User
                && msg
                    .content
                    .iter()
                    .all(|b| matches!(b, ContentBlock::Text { .. }));
            if i > 0 && is_plain_user {
                cut = i;
            }
            running -= msg.approx_chars();
        }
        if cut > 0 {
            self.history.drain(..cut);
        }
    }
}

fn chrono_date() -> String {
    // Avoid pulling chrono just for a date string
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = now / 86_400;
    // Civil-from-days algorithm (Howard Hinnant)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}
