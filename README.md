# rs-cli

以 Rust 寫成的 **MCP-powered agent CLI**：在終端機裡跟 LLM 對話，並透過 [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) 呼叫外部工具。支援 Anthropic 原生 API、Google Gemini 原生 API，以及 OpenAI-compatible 端點（Ollama、OpenRouter 等），內建 Skills 漸進式揭露機制，以及 REPL / one-shot 兩種執行模式。

---

## 專案簡介

rs-cli 把三件事串在一起：

| 元件 | 職責 |
|------|------|
| **Provider** | 串流 LLM 回應（Anthropic SSE / Gemini SSE / OpenAI chat completions SSE） |
| **McpManager** | 啟動 MCP server、聚合工具清單、轉發 tool call |
| **SkillSet** | 從 `SKILL.md` 載入技能目錄，透過內建 `read_skill` 工具按需讀取完整指令 |

Agent loop 負責多輪對話：模型可連續發起 tool call，直到 `stop_reason` 不再是 tool use 為止。REPL 模式下每次 tool call 可選擇性要求使用者確認；one-shot 模式則一律自動批准。

---

## 快速開始

### 需求

- Rust 2024 edition（`cargo` 1.85+）
- 對應 provider 的 API key（見下方環境變數）
- MCP server 若用 stdio 模式，需本機已安裝 `npx`、`uvx` 等啟動命令

### 建置與執行

```bash
cargo build --release
cargo run          # 進入 REPL
cargo run -- "列出我 Notion 裡最近的頁面"   # one-shot
```

**首次啟動**會自動建立設定目錄 `~/.config/rs-cli/`，並寫入範本檔：

```
~/.config/rs-cli/
├── config.toml      # provider、skills、行為設定
├── mcp.json         # MCP server 定義
├── skills/          # 預設 skills 目錄（可自行新增子目錄）
└── history.txt      # REPL 輸入歷史（rustyline 自動維護）
```

編輯 `config.toml` 設定 provider，在 `mcp.json` 填入 token / 路徑後重新執行即可。

---

## 用法

### CLI 旗標

```
rs-cli [OPTIONS] [PROMPT]

Arguments:
  [PROMPT]  單次 prompt；省略則進入互動 REPL

Options:
  --config-dir <DIR>  設定目錄（預設 ~/.config/rs-cli）
  --yes               略過 tool call 確認（REPL 模式）
  -h, --help          說明
  -V, --version       版本
```

| 模式 | 觸發方式 | Tool 批准 |
|------|----------|-----------|
| **REPL** | 不帶 `PROMPT` | 互動確認（`y` / `yes`）；`--yes` 或 `auto_approve = true` 可關閉 |
| **One-shot** | 帶 `PROMPT` 參數 | 一律自動批准 |

### REPL 指令

REPL 啟動後會顯示 model、tools、skills 數量。以 `/` 開頭的是內建指令，其餘文字直接送進 agent loop。

| 指令 | 說明 |
|------|------|
| `/help` | 顯示可用指令 |
| `/tools` | 列出所有 tool（含 MCP 前綴名稱與描述摘要） |
| `/skills` | 列出已載入 skills |
| `/clear` | 清空對話 history（不影響 REPL 輸入歷史檔） |
| `/quit` | 離開（同 `/exit`、`/q`；Ctrl-D 亦可） |

一般對話範例：

```
❯ 幫我查一下 Heptabase 最近更新的 card
⏺ heptabase__search_cards {"query":"..."}
? run heptabase__search_cards with {...}? [y/N] y
✓ heptabase__search_cards (1234 bytes)
```

One-shot 範例：

```bash
export ANTHROPIC_API_KEY=sk-ant-...
rs-cli --yes "用 read_skill 讀取 deploy 技能，然後列出部署步驟"
```

---

## 設定

設定目錄可透過 `--config-dir` 覆寫，預設為 `~/.config/rs-cli`。

### `config.toml`

```toml
[provider]
kind = "anthropic"            # "anthropic" | "gemini" | "openai-compat"
model = "claude-sonnet-4-5"
# base_url = "http://localhost:11434/v1"   # openai-compat 用（Ollama、OpenRouter…）
# api_key_env = "ANTHROPIC_API_KEY"        # 自訂 API key 環境變數名稱
# max_tokens = 8192

# Gemini 範例：
# kind = "gemini"
# model = "gemini-2.5-pro"
# api_key_env = "GEMINI_API_KEY"

# skill_dirs = ["/path/to/extra/skills"]   # 額外 skills 目錄（除 <config_dir>/skills 外）
# auto_approve = false                      # REPL 下自動批准所有 tool call
# max_history_chars = 400000                # 對話 history 字元預算（超出則裁切舊 turn）
```

| 欄位 | 說明 | 預設值 |
|------|------|--------|
| `provider.kind` | Provider 實作 | `anthropic` |
| `provider.model` | 模型 ID | `claude-sonnet-4-5` |
| `provider.base_url` | API 基底 URL | Anthropic: `https://api.anthropic.com`；Gemini: `https://generativelanguage.googleapis.com/v1beta`；OpenAI-compat: `https://api.openai.com/v1` |
| `provider.api_key_env` | 讀取 API key 的環境變數名 | Anthropic: `ANTHROPIC_API_KEY`；Gemini: `GEMINI_API_KEY`；OpenAI-compat: `OPENAI_API_KEY` |
| `provider.max_tokens` | 單次回應 token 上限 | `8192` |
| `skill_dirs` | 額外 skills 掃描路徑 | `[]` |
| `auto_approve` | REPL 自動批准 tool | `false` |
| `max_history_chars` | History 裁切閾值 | `400000` |

Skills 掃描順序：`<config_dir>/skills` 優先，再依序 `skill_dirs`。同名 skill 以**先載入者**為準。

### `mcp.json`

格式與 Cursor / Claude Desktop 的 MCP 設定相容（`mcpServers` 頂層 key）。支援兩種 transport：

**Stdio**（子程序）：

```json
{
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
```

**HTTP**（遠端 streamable HTTP）：

```json
{
  "mcpServers": {
    "remote": {
      "url": "https://example.com/mcp"
    }
  }
}
```

啟動失敗或 `list_tools` 失敗的 server 會印 `warn:` 並跳過，不影響其他 server。聚合後的工具名稱格式為 **`{server}__{tool}`**（雙底線），例如 `notion__search_pages`。

### Skills 目錄結構

每個 skill 是一個子目錄，內含 `SKILL.md`，開頭需有 YAML frontmatter：

```
~/.config/rs-cli/skills/
└── deploy/
    └── SKILL.md
```

```markdown
---
name: deploy
description: Vercel 部署檢查清單與步驟
---

# Deploy

1. 跑 `cargo test`
2. ...
```

- `name` 可省略，預設取目錄名
- `description` 寫進 system prompt 的技能列表（progressive disclosure）
- 完整內容**不**預載；模型需先呼叫 `read_skill` tool 取得全文

### 環境變數

| 變數 | 用途 |
|------|------|
| `ANTHROPIC_API_KEY` | Anthropic provider 預設 API key |
| `GEMINI_API_KEY` | Gemini provider 預設 API key |
| `OPENAI_API_KEY` | OpenAI-compat provider 預設 API key（本地 Ollama 等可留空） |
| `NOTION_TOKEN` 等 | 依 `mcp.json` 各 server 的 `env` 區塊設定 |
| 自訂 | 透過 `api_key_env` 指定任意環境變數名 |

---

## 架構

### 模組結構

```
rs-cli/
├── Cargo.toml
├── src/
│   ├── main.rs           # CLI 解析、組裝 Agent、分派 REPL / one-shot
│   ├── lib.rs
│   ├── config.rs         # config.toml / mcp.json 載入與範本
│   ├── agent.rs          # Agent loop、history 裁切、tool 執行
│   ├── repl.rs           # 互動 REPL（rustyline）
│   ├── skills.rs         # SkillSet 掃描、read_skill 內建 tool
│   ├── mcp/
│   │   └── manager.rs    # MCP 連線、工具聚合、call_tool
│   └── provider/
│       ├── mod.rs        # Provider trait、build_provider
│       ├── types.rs      # Message、ContentBlock、StreamEvent
│       ├── anthropic.rs  # Anthropic Messages API SSE
│       ├── gemini.rs     # Gemini generateContent API SSE
│       ├── openai.rs     # OpenAI-compatible chat completions SSE
│       └── sse.rs        # 共用 SSE parser
└── tests/
    └── agent_flow.rs     # mock HTTP server 整合測試
```

### 資料流

```mermaid
flowchart TB
    subgraph Entry
        CLI[main.rs CLI]
    end

    subgraph Config
        CFG[config.toml]
        MCP[mcp.json]
        SKD[skills/]
    end

    subgraph Core
        REPL[repl.rs]
        AGT[agent.rs Agent]
    end

    subgraph Backends
        PRV[Provider trait]
        MCPM[McpManager]
        SKL[SkillSet]
    end

    CLI --> CFG & MCP & SKD
    CFG --> PRV
    MCP --> MCPM
    SKD --> SKL
    CLI --> AGT
    REPL -->|run_turn| AGT
    AGT --> PRV
    AGT --> MCPM
    AGT --> SKL
    PRV -->|stream_chat SSE| AGT
    MCPM -->|server__tool| AGT
    SKL -->|read_skill| AGT
```

1. **啟動**：載入設定 → 掃描 skills → `build_provider` → `McpManager::start` → `Agent::new`
2. **使用者輸入**（REPL 或 one-shot）→ `Agent::run_turn`
3. **串流**：Provider 回傳 `StreamEvent`（文字 delta、tool use start/input delta、stop reason）
4. **Tool 執行**：依序詢問批准 → 並行 `execute_tool` → 結果寫回 history → loop 直到無 tool call

### Provider trait

```rust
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
```

三個實作將 provider 專屬格式統一為內部 `Message` / `ContentBlock` 模型：

| 實作 | `kind` | 預設 `base_url` | API key 環境變數 |
|------|--------|-----------------|------------------|
| `AnthropicProvider` | `anthropic` | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` |
| `GeminiProvider` | `gemini` | `https://generativelanguage.googleapis.com/v1beta` | `GEMINI_API_KEY` |
| `OpenAiCompatProvider` | `openai-compat` | `https://api.openai.com/v1` | `OPENAI_API_KEY`（可缺省） |

Gemini 的 function call 沒有 id 概念（以 name 配對），provider 內部會為每個 call 合成一個 `call_N` id 以符合內部 `ToolUse`/`ToolResult` 模型，並在下一輪序列化請求時反查對應的 function name。Gemini 的 `finishReason` 即使在呼叫工具時通常仍回報 `STOP`，因此串流結束時只要偵測到任何 function call，就會強制把 `stop_reason` 覆寫為 `ToolUse`。

### McpManager 工具前綴

- 分隔符：`__`（雙底線）
- 聚合：`notion` server 的 `search` tool → `notion__search`
- `owns_tool(name)` 用前綴解析 server 名稱
- `call_tool` 拆回 `(server, tool)` 轉發給對應 MCP client

### 內建 `read_skill` tool

當 `SkillSet` 非空時，Agent 自動註冊：

- **名稱**：`read_skill`
- **輸入**：`{ "name": "<skill-name>" }`
- **行為**：回傳 `SKILL.md` 全文

System prompt 只列出 skill 名稱與 description，引導模型在相關任務前先讀取完整指令（progressive disclosure）。

### Agent loop 狀態機

```
┌─────────────┐
│  user turn  │  history += user message → trim_history
└──────┬──────┘
       ▼
┌─────────────┐
│ stream_chat │  消費 StreamEvent，累積 text + pending tools
└──────┬──────┘
       ▼
┌─────────────┐
│ record asst │  history += assistant blocks (text + tool_use)
└──────┬──────┘
       ▼
   tool calls? ──no──► 結束（MaxTokens 時 emit Warning）
       │
      yes & stop_reason == ToolUse
       ▼
┌─────────────┐
│  approve    │  逐個詢問；拒絕則寫 error tool_result
└──────┬──────┘
       ▼
┌─────────────┐
│ execute     │  join_all 並行：read_skill / MCP / unknown
└──────┬──────┘
       ▼
┌─────────────┐
│ tool results│  history += user message (tool_result blocks)
└──────┬──────┘  → trim_history → loop
```

`StopReason::ToolUse` 才會進入 tool 執行；否則直接結束 turn（含 `EndTurn`、`MaxTokens`、`Other`）。

### History 裁切

`trim_history()` 以 `Message::approx_chars()` 估算總字元數。超出 `max_history_chars` 時，從**最舊的 plain user text message** 邊界開始 `drain`，確保 `tool_use` / `tool_result` 配對不被拆散。

---

## 開發

### 執行測試

```bash
cargo test
```

整合測試 `tests/agent_flow.rs` 會：

- 啟動 mock HTTP SSE server 模擬 Anthropic / OpenAI 串流
- 驗證 `read_skill` → tool result → 第二輪回應的完整 agent loop
- 確認 system prompt 含 skill 列表、history 序列化正確

單元測試分散在 `config.rs`（設定範本建立）、`skills.rs`（frontmatter 解析）等模組。

### 專案結構（精簡）

```
rs-cli/
├── README.md
├── Cargo.toml
├── Cargo.lock
├── src/
│   ├── main.rs
│   ├── lib.rs
│   ├── config.rs
│   ├── agent.rs
│   ├── repl.rs
│   ├── skills.rs
│   ├── mcp/
│   │   ├── mod.rs
│   │   └── manager.rs
│   └── provider/
│       ├── mod.rs
│       ├── types.rs
│       ├── anthropic.rs
│       ├── gemini.rs
│       ├── openai.rs
│       └── sse.rs
└── tests/
    └── agent_flow.rs
```

### 主要依賴

| Crate | 用途 |
|-------|------|
| `clap` | CLI 解析 |
| `rmcp` | MCP client（stdio / streamable HTTP） |
| `reqwest` | Provider HTTP + SSE |
| `rustyline` | REPL 行編輯與 history |
| `tokio` | 非同步 runtime |
| `toml` / `serde_json` | 設定解析 |

---

## 授權

本專案尚未指定授權條款；使用前請自行確認。
