use std::collections::BTreeMap;

use anyhow::{Context, Result};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tokio::process::Command;

use crate::config::{McpConfig, McpServerConfig};
use crate::provider::types::ToolDef;

/// Separator between server name and tool name in the aggregated tool list.
const SEP: &str = "__";

pub struct McpManager {
    clients: BTreeMap<String, RunningService<RoleClient, ()>>,
    tools: Vec<ToolDef>,
}

impl McpManager {
    /// Connects to every configured server and aggregates their tools.
    /// Servers that fail to start are reported through `warn` and skipped.
    pub async fn start(cfg: &McpConfig, warn: impl Fn(&str)) -> Result<Self> {
        let mut clients = BTreeMap::new();
        let mut tools = Vec::new();

        for (name, server) in &cfg.mcp_servers {
            match Self::connect(server).await {
                Ok(client) => {
                    match client.list_all_tools().await {
                        Ok(server_tools) => {
                            for t in server_tools {
                                tools.push(ToolDef {
                                    name: format!("{name}{SEP}{}", t.name),
                                    description: t
                                        .description
                                        .map(|d| d.to_string())
                                        .unwrap_or_default(),
                                    input_schema: Value::Object((*t.input_schema).clone()),
                                });
                            }
                        }
                        Err(e) => warn(&format!("mcp server '{name}': list_tools failed: {e}")),
                    }
                    clients.insert(name.clone(), client);
                }
                Err(e) => warn(&format!("mcp server '{name}': failed to start: {e:#}")),
            }
        }

        Ok(Self { clients, tools })
    }

    async fn connect(server: &McpServerConfig) -> Result<RunningService<RoleClient, ()>> {
        match server {
            McpServerConfig::Stdio { command, args, env } => {
                let mut cmd = Command::new(command);
                cmd.args(args);
                for (k, v) in env {
                    cmd.env(k, v);
                }
                let transport = TokioChildProcess::new(cmd).context("spawning process")?;
                Ok(().serve(transport).await?)
            }
            McpServerConfig::Http { url } => {
                let transport = StreamableHttpClientTransport::from_uri(url.clone());
                Ok(().serve(transport).await?)
            }
        }
    }

    pub fn tools(&self) -> &[ToolDef] {
        &self.tools
    }

    /// Returns true if the (prefixed) tool name belongs to an MCP server.
    pub fn owns_tool(&self, prefixed_name: &str) -> bool {
        prefixed_name
            .split_once(SEP)
            .is_some_and(|(server, _)| self.clients.contains_key(server))
    }

    /// Calls a tool by its prefixed name. Returns (text_output, is_error).
    pub async fn call_tool(&self, prefixed_name: &str, input: Value) -> Result<(String, bool)> {
        let (server, tool) = prefixed_name
            .split_once(SEP)
            .with_context(|| format!("malformed tool name: {prefixed_name}"))?;
        let client = self
            .clients
            .get(server)
            .with_context(|| format!("unknown mcp server: {server}"))?;

        let arguments = match input {
            Value::Object(map) => Some(map),
            Value::Null => None,
            other => anyhow::bail!("tool input must be a JSON object, got: {other}"),
        };

        let mut params = CallToolRequestParams::new(tool.to_string());
        params.arguments = arguments;
        let result = client.call_tool(params).await?;

        let mut parts = Vec::new();
        for block in &result.content {
            if let Some(text) = block.as_text() {
                parts.push(text.text.clone());
            } else if let Ok(v) = serde_json::to_string(block) {
                parts.push(v);
            }
        }
        if parts.is_empty() {
            if let Some(structured) = &result.structured_content {
                parts.push(structured.to_string());
            }
        }
        Ok((parts.join("\n"), result.is_error.unwrap_or(false)))
    }

    pub async fn shutdown(self) {
        for (_, client) in self.clients {
            let _ = client.cancel().await;
        }
    }
}
