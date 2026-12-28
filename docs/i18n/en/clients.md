# Clients & ADEs

Bring your own chat app, AI IDE, or Agentic Development Environment (`ADE`). `mmmux` exposes standard Streamable HTTP MCP (with OAuth 2.1) and local loopback MCP so any compatible client works out of the box.

## 1. 3-Tier Entry Ladder

The golden paradigm pairs **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Middleware & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**:

| Tier | Entry Surface | Profile & Transport | Examples |
| --- | --- | --- | --- |
| **Tier 1 (Personal Bots)** | **Autonomous Cloud Agents & Bots** | Engine 1 OAuth 2.1 MCP + Webhook Wake + Desktop Supervisor | `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` *(planned / verifying)* |
| **Tier 2 (Conversational Chats)** | **Native MCP / Browser Bridge** | Direct OAuth MCP or Engine 2 Chrome MV3 Extension (`SemiAutoDraft` / idle `AutoSendWhenIdle`, no wrapper browser) + Desktop Supervisor | Direct: `ChatGPT`, `Grok`, `Perplexity`, `Notion AI`, `Gemini Enterprise`; Bridge: `ChatGPT Web`, `Gemini Web`, `DeepSeek`, `Doubao`; MCP Connectors Verifying: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` |
| **Tier 3 (Coding ADEs / IDEs)** | **Local IDEs, ADEs & CLIs** | Unified `/mcp` (`20`-tool) cross-machine P2P / Relay | `Cursor` *(verified)*; `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Zed`, `Cline` *(verifying)* |
| **Desktop Chat** | **Multi-Model Desktop Apps** | Unified `/mcp` (`20`-tool default, `?profile=consumer` optional) | `ChatGPT Desktop`, `Cherry Studio`, `T3 Chat` |

## 2. Standard MCP Connection (`Streamable HTTP` / Loopback)

### Verification Status & Plan / Regional Limits

- **Direct Connect (OAuth / Remote MCP — Verified)**: `ChatGPT` *(Pro/Business/Enterprise/Desktop; custom MCP & write actions depend on plan/workspace policy)*, `Grok` *(plan & regional limits apply)*, `Perplexity` *(plan & client limits apply)*, `Notion AI` *(workspace plan & admin policy apply)*, `Gemini Enterprise` *(org plan & regional limits apply)*, `Cursor`.
- **Browser Extension Bridge (No Enterprise Plan Needed — Verified)**: `ChatGPT Web` *(incl. Free/Plus)*, `Gemini Web`, `DeepSeek`, `Doubao`.
- **MCP Connectors — Planned / In Verification (Not Yet Marked Supported)**: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` *(subject to vendor plan, workspace admin policy, and regional availability)*, plus Personal Bots & Coding ADEs (`Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Antigravity`, `Codex`).

For AI IDEs, ADEs, and desktop chat clients (`Cursor`, `ChatGPT Desktop`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline`, `Cherry Studio`), add your unified remote `/mcp` or local loopback URL to your client's `mcpServers` config:

```json
{
  "mcpServers": {
    "mmmux": {
      "url": "https://your-worker.workers.dev/mcp"
    }
  }
}
```

For remote MCP Web AI connectors (verified: `ChatGPT`, `Grok`, `Perplexity`, `Notion AI`, `Gemini Enterprise`; in verification: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot`):

1. Open your AI platform's MCP / Connector settings.
2. Add your `/mcp` endpoint URL (`https://your-worker.workers.dev/mcp`).
3. Complete OAuth and approve the pairing code in your local terminal.

## 3. Golden Paradigm & Token-Value Workflows

- **Cloud Brain + Local Hands**: Orchestrate from `Muse`, `GrokBot`, `ChatGPT Dot`, or `Gemini Agent` on mobile or web while local coding agents execute in parallel and `[mmmux wake]` reports completions back automatically.
- **Maximize Token Value**: Let your cloud subscription handle planning and arbitration, offload multi-choice and permission blockers to the Desktop Supervisor, and keep primary chat context ultra-compact via `final_excerpt`-first inbox summaries.
- **No Wrapper Browser**: Standard Web Chats (`ChatGPT Web`, `Gemini Web`, `DeepSeek`, `Doubao`) stay in your real browser tabs via the Engine 2 MV3 extension (`SemiAutoDraft` default or idle-guarded `AutoSendWhenIdle`), while local IDEs (`Cursor`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`) share the same `mmmuxd` 3-tier safety guard and zero-replay dedupe plane.
