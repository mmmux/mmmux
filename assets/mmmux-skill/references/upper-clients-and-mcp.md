# Upper Clients, Golden Paradigm & 3-Tier Entry Ladder

`mmmux` exposes one unified MCP & OAuth 2.1 surface (`https://app.mmmux.com/mcp` or local `mm mcp`) to any upper orchestrator, implementing the Golden Paradigm: **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Middleware & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**.

## 3-Tier Entry Ladder

1. **Tier 1 (Recommended Primary) — Autonomous Cloud Agents & Bots**: `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` via Engine 1 OAuth 2.1 MCP + signed HMAC Webhook Wake + Desktop Supervisor.
2. **Tier 2 — Turn-Based Web Chats (No Wrapper Browser)**: `ChatGPT`, `Grok`, `Gemini`, `Perplexity`, `Notion AI`, `DeepSeek`, `Doubao` (plus `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` in verification) via direct OAuth MCP or Engine 2 Chrome MV3 Extension (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle` DOM receipt injection) + Desktop Supervisor.
3. **Tier 3 — Local IDEs / ADEs / CLIs**: `Cursor`, `Codex`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB` via Pro 21-Tool surface over local stdio (`mm mcp`) or cross-machine P2P / Relay.

## Quick Onboarding Matrix (`mm mcp --print-config`)

| Client / Mode | Setup Entry | Auth / Scope Notes |
| --- | --- | --- |
| Claude Code | `claude mcp add mmmux -- mm mcp --workspace /path/to/repo` | Local stdio, Pro 21 tools by default |
| Codex CLI | `[mcp_servers.mmmux]` with `command = "mm"`, `args = ["mcp", "--workspace", "/path/to/repo"]` | Local stdio, explicit workspace allowlist |
| Cursor / Mira | `mcpServers.mmmux` JSON emitted by `mm mcp --print-config` | Add `--profile consumer` for 8-tool compact mode |
| Remote OAuth / Bots | `https://app.mmmux.com/mcp` | OAuth 2.1 PKCE or scoped PAT (`allowed_devices`, `allowed_tools`, `allowed_workspace_prefixes`) |

## Token-Value Maximization & User Toolchain Passthrough

- Maximize existing cloud monthly subscriptions (planning, task breakdown, arbitration) and local models/agents (parallel execution, cross-audit) via compact inbox, `[mmmux wake]` receipts, and in-tray/supervisor blocker resolution.
- Upper clients keep their own native Skills, Prompts, and external MCP servers; `mmmux` acts strictly as the **execution & supervision middleware** (`Run / Task / Dispatch / Decision Gate / SessionStream`) without hijacking top-level chat orchestration.
