use std::io::Write;

use anyhow::Result;
use owo_colors::OwoColorize;
use rustyline::error::ReadlineError;
use rustyline::DefaultEditor;
use serde_json::Value;

use crate::agent::{Agent, AgentEvent};

pub async fn run(mut agent: Agent, auto_approve: bool) -> Result<()> {
    let mut rl = DefaultEditor::new()?;
    let history_path = crate::config::default_config_dir().join("history.txt");
    let _ = rl.load_history(&history_path);

    println!(
        "{} model={} tools={} skills={}  ({} for help)",
        "rs-cli".bold().green(),
        agent.model().cyan(),
        agent.tools().len(),
        agent.skills().iter().count(),
        "/help".dimmed(),
    );

    loop {
        let line = match rl.readline(&format!("{} ", "❯".magenta())) {
            Ok(l) => l,
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(e.into()),
        };
        let input = line.trim();
        if input.is_empty() {
            continue;
        }
        let _ = rl.add_history_entry(input);

        match input {
            "/quit" | "/exit" | "/q" => break,
            "/help" => {
                print_help();
                continue;
            }
            "/clear" => {
                agent.clear_history();
                println!("{}", "history cleared".dimmed());
                continue;
            }
            "/tools" => {
                for t in agent.tools() {
                    println!("  {}  {}", t.name.cyan(), truncate(&t.description, 100).dimmed());
                }
                continue;
            }
            "/skills" => {
                if agent.skills().is_empty() {
                    println!("{}", "no skills loaded".dimmed());
                }
                for s in agent.skills().iter() {
                    println!("  {}  {}", s.name.cyan(), truncate(&s.description, 100).dimmed());
                }
                continue;
            }
            _ if input.starts_with('/') => {
                println!("{}", "unknown command (try /help)".red());
                continue;
            }
            _ => {}
        }

        let mut ui = |ev: AgentEvent| render_event(ev);
        let mut approve = |name: &str, input: &Value| {
            if auto_approve {
                return true;
            }
            prompt_approval(name, input)
        };

        match agent.run_turn(input.to_string(), &mut ui, &mut approve).await {
            Ok(()) => println!(),
            Err(e) => eprintln!("\n{} {e:#}", "error:".red().bold()),
        }
    }

    let _ = rl.save_history(&history_path);
    agent.shutdown().await;
    Ok(())
}

fn render_event(ev: AgentEvent) {
    match ev {
        AgentEvent::TextDelta(t) => {
            print!("{t}");
            let _ = std::io::stdout().flush();
        }
        AgentEvent::ToolCallStart { name, input } => {
            let args = truncate(&input.to_string(), 120);
            println!("\n{} {}{}", "⏺".yellow(), name.bold(), format!(" {args}").dimmed());
        }
        AgentEvent::ToolCallEnd {
            name,
            is_error,
            output_len,
        } => {
            if is_error {
                println!("{} {} {}", "✗".red(), name, "failed".red());
            } else {
                println!(
                    "{} {} {}",
                    "✓".green(),
                    name,
                    format!("({output_len} bytes)").dimmed()
                );
            }
        }
        AgentEvent::Warning(msg) => {
            eprintln!("\n{} {msg}", "warn:".yellow());
        }
    }
}

fn prompt_approval(name: &str, input: &Value) -> bool {
    print!(
        "{} run {} with {}? [y/N] ",
        "?".cyan().bold(),
        name.bold(),
        truncate(&input.to_string(), 200)
    );
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim(), "y" | "Y" | "yes")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

fn print_help() {
    println!(
        "  /tools   list available tools\n\
         \x20 /skills  list loaded skills\n\
         \x20 /clear   clear conversation history\n\
         \x20 /quit    exit (also Ctrl-D)"
    );
}
