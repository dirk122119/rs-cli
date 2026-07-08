use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use owo_colors::OwoColorize;
use serde_json::Value;

use rs_cli::agent::{Agent, AgentEvent};
use rs_cli::mcp::McpManager;
use rs_cli::skills::SkillSet;
use rs_cli::{config, provider, repl};

#[derive(Parser)]
#[command(name = "rs-cli", about = "MCP-powered agent CLI", version)]
struct Cli {
    /// One-shot prompt; omit to start the interactive REPL
    prompt: Option<String>,

    /// Config directory (default: ~/.config/rs-cli)
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Execute tool calls without asking for confirmation
    #[arg(long)]
    yes: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_dir = cli.config_dir.unwrap_or_else(config::default_config_dir);

    let cfg = config::load_config(&config_dir)?;
    let mcp_cfg = config::load_mcp_config(&config_dir)?;

    let warn = |msg: &str| eprintln!("{} {msg}", "warn:".yellow());

    // Skills: <config_dir>/skills plus any extra dirs from config
    let mut skill_dirs = vec![config_dir.join("skills")];
    skill_dirs.extend(cfg.skill_dirs.clone());
    let skill_set = SkillSet::load(&skill_dirs, warn);

    let provider = provider::build_provider(&cfg.provider)?;

    if !mcp_cfg.mcp_servers.is_empty() {
        eprintln!(
            "{}",
            format!("starting {} mcp server(s)...", mcp_cfg.mcp_servers.len()).dimmed()
        );
    }
    let mcp = McpManager::start(&mcp_cfg, warn).await?;

    let mut agent = Agent::new(provider, mcp, skill_set, cfg.max_history_chars);

    match cli.prompt {
        Some(prompt) => {
            // One-shot mode: tool calls are auto-approved (no interactive prompt)
            let mut ui = |ev: AgentEvent| match ev {
                AgentEvent::TextDelta(t) => {
                    use std::io::Write;
                    print!("{t}");
                    let _ = std::io::stdout().flush();
                }
                AgentEvent::ToolCallStart { name, .. } => {
                    eprintln!("\n{} {}", "⏺".yellow(), name.bold());
                }
                AgentEvent::ToolCallEnd { .. } => {}
                AgentEvent::Warning(msg) => eprintln!("{} {msg}", "warn:".yellow()),
            };
            let mut approve = |_: &str, _: &Value| true;
            agent.run_turn(prompt, &mut ui, &mut approve).await?;
            println!();
            agent.shutdown().await;
            Ok(())
        }
        None => repl::run(agent, cli.yes || cfg.auto_approve).await,
    }
}
