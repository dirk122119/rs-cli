use std::path::PathBuf;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use rs_cli::agent::{Agent, AgentEvent};
use rs_cli::config::{McpConfig, ProviderConfig, ProviderKind};
use rs_cli::mcp::McpManager;
use rs_cli::provider::build_provider;
use rs_cli::skills::SkillSet;

fn sse_body(events: &[&str]) -> String {
    events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>()
}

/// Minimal HTTP server that answers each incoming request with the next canned
/// SSE body, then verifies the request bodies afterwards.
async fn spawn_mock(responses: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        for body in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let mut req = Vec::new();
            // Read until end of headers plus content-length body
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let content_length = text
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(str::trim).map(String::from))
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if req.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&req);
            let body_start = text.find("\r\n\r\n").unwrap() + 4;
            requests.push(text[body_start..].to_string());

            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

fn make_skill_dir() -> tempdir::TempDir {
    let dir = tempdir::TempDir::new("rs-cli-skills").unwrap();
    let skill = dir.path().join("greeting");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: greeting\ndescription: How to greet properly\n---\n\nAlways greet with HELLO_FROM_SKILL.\n",
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn anthropic_agent_loop_with_read_skill() {
    // Turn 1: model calls read_skill; turn 2: model answers with text.
    let turn1 = sse_body(&[
        r#"{"type":"message_start"}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"read_skill"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"name\":"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"greeting\"}"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let turn2 = sse_body(&[
        r#"{"type":"message_start"}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"HELLO"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" WORLD"}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let (base_url, server) = spawn_mock(vec![turn1, turn2]).await;

    // SAFETY: test-only; single-threaded test runner
    unsafe { std::env::set_var("RS_CLI_TEST_KEY", "test-key") };
    let cfg = ProviderConfig {
        kind: ProviderKind::Anthropic,
        model: "test-model".into(),
        base_url: Some(base_url),
        api_key_env: Some("RS_CLI_TEST_KEY".into()),
        max_tokens: 1024,
    };
    let provider = build_provider(&cfg).unwrap();

    let skill_dir = make_skill_dir();
    let skills = SkillSet::load(&[PathBuf::from(skill_dir.path())], |_| {});
    assert_eq!(skills.iter().count(), 1);

    let mcp = McpManager::start(&McpConfig::default(), |_| {}).await.unwrap();
    let mut agent = Agent::new(provider, mcp, skills, 400_000);

    let mut text = String::new();
    let mut tool_calls: Vec<String> = Vec::new();
    let mut ui = |ev: AgentEvent| match ev {
        AgentEvent::TextDelta(t) => text.push_str(t),
        AgentEvent::ToolCallStart { name, .. } => tool_calls.push(name.to_string()),
        _ => {}
    };
    let mut approve = |_: &str, _: &Value| true;

    agent
        .run_turn("greet me".into(), &mut ui, &mut approve)
        .await
        .unwrap();

    assert_eq!(text, "HELLO WORLD");
    assert_eq!(tool_calls, vec!["read_skill"]);

    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    // Second request must contain the tool result with the skill content
    let second: Value = serde_json::from_str(&requests[1]).unwrap();
    let messages = second["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "user");
    let result_text = last["content"][0]["content"].as_str().unwrap();
    assert!(result_text.contains("HELLO_FROM_SKILL"));
    // Skill list must be advertised in the system prompt
    assert!(second["system"].as_str().unwrap().contains("greeting"));
}

#[tokio::test]
async fn openai_streaming_text_and_tool_calls() {
    let turn1 = sse_body(&[
        r#"{"choices":[{"delta":{"role":"assistant","content":"Hi"},"finish_reason":null}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_skill","arguments":""}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"name\":\"greeting\"}"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let turn2 = sse_body(&[
        r#"{"choices":[{"delta":{"content":"done"},"finish_reason":null}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "[DONE]",
    ]);
    let (base_url, server) = spawn_mock(vec![turn1, turn2]).await;

    // SAFETY: test-only; single-threaded test runner
    unsafe { std::env::set_var("RS_CLI_TEST_KEY", "test-key") };
    let cfg = ProviderConfig {
        kind: ProviderKind::OpenaiCompat,
        model: "gpt-test".into(),
        base_url: Some(base_url),
        api_key_env: Some("RS_CLI_TEST_KEY".into()),
        max_tokens: 1024,
    };
    let provider = build_provider(&cfg).unwrap();

    let skill_dir = make_skill_dir();
    let skills = SkillSet::load(&[PathBuf::from(skill_dir.path())], |_| {});
    let mcp = McpManager::start(&McpConfig::default(), |_| {}).await.unwrap();
    let mut agent = Agent::new(provider, mcp, skills, 400_000);

    let mut text = String::new();
    let mut ui = |ev: AgentEvent| {
        if let AgentEvent::TextDelta(t) = ev {
            text.push_str(t)
        }
    };
    let mut approve = |_: &str, _: &Value| true;
    agent
        .run_turn("go".into(), &mut ui, &mut approve)
        .await
        .unwrap();

    assert_eq!(text, "Hidone");

    let requests = server.await.unwrap();
    let second: Value = serde_json::from_str(&requests[1]).unwrap();
    let messages = second["messages"].as_array().unwrap();
    // Expect a tool role message carrying the skill content
    let tool_msg = messages
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool message present");
    assert_eq!(tool_msg["tool_call_id"], "call_1");
    assert!(tool_msg["content"].as_str().unwrap().contains("HELLO_FROM_SKILL"));
}

#[tokio::test]
async fn gemini_streaming_text_and_function_calls() {
    let turn1 = sse_body(&[
        r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"read_skill","args":{"name":"greeting"}}}]},"finishReason":"STOP"}]}"#,
    ]);
    let turn2 = sse_body(&[
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"HELLO"}]}}]}"#,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":" WORLD"}]},"finishReason":"STOP"}]}"#,
    ]);
    let (base_url, server) = spawn_mock(vec![turn1, turn2]).await;

    // SAFETY: test-only; single-threaded test runner
    unsafe { std::env::set_var("RS_CLI_TEST_KEY", "test-key") };
    let cfg = ProviderConfig {
        kind: ProviderKind::Gemini,
        model: "gemini-test".into(),
        base_url: Some(base_url),
        api_key_env: Some("RS_CLI_TEST_KEY".into()),
        max_tokens: 1024,
    };
    let provider = build_provider(&cfg).unwrap();

    let skill_dir = make_skill_dir();
    let skills = SkillSet::load(&[PathBuf::from(skill_dir.path())], |_| {});
    let mcp = McpManager::start(&McpConfig::default(), |_| {}).await.unwrap();
    let mut agent = Agent::new(provider, mcp, skills, 400_000);

    let mut text = String::new();
    let mut tool_calls: Vec<String> = Vec::new();
    let mut ui = |ev: AgentEvent| match ev {
        AgentEvent::TextDelta(t) => text.push_str(t),
        AgentEvent::ToolCallStart { name, .. } => tool_calls.push(name.to_string()),
        _ => {}
    };
    let mut approve = |_: &str, _: &Value| true;

    agent
        .run_turn("greet me".into(), &mut ui, &mut approve)
        .await
        .unwrap();

    assert_eq!(text, "HELLO WORLD");
    assert_eq!(tool_calls, vec!["read_skill"]);

    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    let second: Value = serde_json::from_str(&requests[1]).unwrap();
    let contents = second["contents"].as_array().unwrap();
    let last = contents.last().unwrap();
    assert_eq!(last["role"], "user");
    let response = &last["parts"][0]["functionResponse"];
    assert_eq!(response["name"], "read_skill");
    assert!(response["response"]["content"]
        .as_str()
        .unwrap()
        .contains("HELLO_FROM_SKILL"));
    assert!(second["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .contains("greeting"));
}
