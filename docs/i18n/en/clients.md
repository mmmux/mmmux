# Clients & ADEs

Bring your own chat app, AI IDE, or Agentic Development Environment (`ADE`). `mmmux` exposes standard Streamable HTTP MCP (with OAuth 2.1) and local loopback MCP so any compatible client works out of the box.

## 1. 3-Tier Entry Ladder

The golden paradigm pairs **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Middleware & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**:

| Tier | Entry Surface | Profile & Transport | Examples |
| --- | --- | --- | --- |
| **Tier 1 (Recommended Primary)** | **Autonomous Cloud Agents & Bots** | Engine 1 OAuth 2.1 MCP + Webhook Wake + Desktop Supervisor | `Gemini Agent`, `Claude / Claude Duet`, `ChatGPT Dots`, `Grokbot`, `Muse` |
| **Tier 2** | **Turn-Based Web Chats** | Engine 2 Chrome MV3 Extension (`SemiAutoDraft` / idle `AutoSendWhenIdle`, no wrapper browser) + Desktop Supervisor | `ChatGPT`, `Claude`, `Gemini`, `DeepSeek`, `Grok`, `Perplexity`, `Notion AI` |
| **Tier 3** | **Local IDEs, ADEs & CLIs** | Pro (`?profile=pro`, `18`-tool) cross-machine P2P / Relay | `Cursor`, `Claude Code`, `Codex`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Zed`, `Cline` |
| **Desktop Chat** | **Multi-Model Desktop Apps** | Default (`6`-tool) or `?profile=pro` | `Claude Desktop`, `Cherry Studio`, `T3 Chat` |

## 2. Standard MCP Connection (`Streamable HTTP` / Loopback)

For AI IDEs, ADEs, and desktop chat clients (`Cursor`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline`, `Cherry Studio`, `Claude Desktop`), add your remote `/mcp?profile=pro` or local loopback URL to your client's `mcpServers` config:

```json
{
  "mcpServers": {
    "mmmux": {
      "url": "https://your-worker.workers.dev/mcp?profile=pro"
    }
  }
}
```

For Web AI connectors (`ChatGPT`, `Claude`, `Gemini`, `Grok`, `Perplexity`, `Notion AI`):

1. Open your AI platform's MCP / Connector settings.
2. Add your `/mcp` endpoint URL (`https://your-worker.workers.dev/mcp`).
3. Complete OAuth and approve the pairing code in your local terminal.

## 3. Golden Paradigm & Token-Value Workflows

- **Cloud Brain + Local Hands**: Orchestrate from `Gemini Agent`, `Claude / Claude Duet`, `ChatGPT Dots`, `Grokbot`, or `Muse` on mobile or web while local coding agents execute in parallel and `[mmmux wake]` reports completions back automatically.
- **Maximize Token Value**: Let your cloud subscription handle planning and arbitration, offload multi-choice and permission blockers to the Desktop Supervisor, and keep primary chat context ultra-compact via `final_excerpt`-first inbox summaries.
- **No Wrapper Browser**: Standard Web Chats (`ChatGPT`, `Claude`, `Gemini`, `DeepSeek`, `Grok`) stay in your real browser tabs via the Engine 2 MV3 extension (`SemiAutoDraft` default or idle-guarded `AutoSendWhenIdle`), while local IDEs (`Cursor`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`) share the same `mmmuxd` 3-tier safety guard and zero-replay dedupe plane.
