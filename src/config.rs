use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub provider: ProviderConfig,
    /// Extra skill directories in addition to <config_dir>/skills
    #[serde(default)]
    pub skill_dirs: Vec<PathBuf>,
    /// Execute tool calls without asking for confirmation
    #[serde(default)]
    pub auto_approve: bool,
    /// Rough char budget for conversation history before old turns are dropped
    #[serde(default = "default_max_history_chars")]
    pub max_history_chars: usize,
}

fn default_max_history_chars() -> usize {
    400_000
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    #[serde(default)]
    pub kind: ProviderKind,
    #[serde(default = "default_model")]
    pub model: String,
    pub base_url: Option<String>,
    /// Env var holding the API key; defaults per provider kind
    pub api_key_env: Option<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

fn default_model() -> String {
    "claude-sonnet-4-5".into()
}

fn default_max_tokens() -> u32 {
    8192
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::Anthropic,
            model: default_model(),
            base_url: None,
            api_key_env: None,
            max_tokens: default_max_tokens(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    #[default]
    Anthropic,
    OpenaiCompat,
    Gemini,
}

#[derive(Debug, Deserialize, Default)]
pub struct McpConfig {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum McpServerConfig {
    Http {
        url: String,
    },
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
}

pub fn default_config_dir() -> PathBuf {
    dirs::home_dir()
        .expect("cannot resolve home directory")
        .join(".config")
        .join("rs-cli")
}

const CONFIG_TEMPLATE: &str = r#"[provider]
kind = "anthropic"            # "anthropic" | "openai-compat" | "gemini"
model = "claude-sonnet-4-5"
# base_url = "http://localhost:11434/v1"   # for openai-compat (Ollama, OpenRouter, ...)
# api_key_env = "ANTHROPIC_API_KEY"        # env var holding the API key; "GEMINI_API_KEY" default for gemini
# max_tokens = 8192

# Example Gemini setup:
# kind = "gemini"
# model = "gemini-2.5-pro"
# api_key_env = "GEMINI_API_KEY"

# skill_dirs = ["/path/to/extra/skills"]
# auto_approve = false
"#;

const MCP_TEMPLATE: &str = r#"{
  "mcpServers": {
    "notion": {
      "command": "npx",
      "args": ["-y", "@notionhq/notion-mcp-server"],
      "env": { "NOTION_TOKEN": "YOUR_NOTION_INTEGRATION_TOKEN" }
    },
    "heptabase": {
      "command": "npx",
      "args": ["-y", "@heptabase/mcp"]
    },
    "gsheets": {
      "command": "uvx",
      "args": ["mcp-google-sheets"],
      "env": { "SERVICE_ACCOUNT_PATH": "/path/to/service-account.json" }
    }
  }
}
"#;

pub fn load_config(dir: &Path) -> Result<Config> {
    let path = dir.join("config.toml");
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&path, CONFIG_TEMPLATE)?;
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

pub fn load_mcp_config(dir: &Path) -> Result<McpConfig> {
    let path = dir.join("mcp.json");
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(&path, MCP_TEMPLATE)?;
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempdir::TempDir;

    #[test]
    fn creates_default_config_files() {
        let dir = TempDir::new("rs-cli-config").unwrap();
        let cfg = load_config(dir.path()).unwrap();
        assert_eq!(cfg.provider.kind, ProviderKind::Anthropic);
        let mcp = load_mcp_config(dir.path()).unwrap();
        assert!(mcp.mcp_servers.contains_key("notion"));
        assert!(mcp.mcp_servers.contains_key("heptabase"));
        assert!(mcp.mcp_servers.contains_key("gsheets"));
    }
}
