# Clients & ADEs

Bring your own chat app, AI IDE, or Agentic Development Environment (`ADE`). `mmmux` exposes standard Streamable HTTP MCP (with OAuth 2.1) and local loopback MCP so every AI you already use connects to every machine you own through one zero-trust narrow waist.

## 1. 3-Tier Entry Ladder

The golden paradigm pairs **Cloud Primary Agent (Orchestrator Brain) + `mmmux` (Zero-Trust Control, Multi-Kernel Middleware & Wake Router) + Local Coding Agents / Compute (Hands & Feet)**:

| Tier | Entry Surface | Profile & Transport | Examples |
| --- | --- | --- | --- |
| **Tier 1 (Personal Bots)** | **Autonomous Cloud Agents & Bots** | Engine 1 OAuth 2.1 MCP + Webhook Wake + NSH Supervisor | `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` *(planned / verifying)* |
| **Tier 2 (Conversational Chats)** | **Native MCP / Browser Bridge** | Direct OAuth MCP or Engine 2 Chrome MV3 `26.1228.22` Extension (`SemiAutoDraft` / idle `AutoSendWhenIdle`, no wrapper browser) + NSH Supervisor | Direct: `ChatGPT`, `Grok`, `Perplexity`, `Notion AI`, `Gemini Enterprise`; Bridge: `ChatGPT Web`, `Gemini Web`, `DeepSeek`, `Doubao`; MCP Connectors Verifying: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` |
| **Tier 3 (Coding ADEs / IDEs)** | **Local IDEs, ADEs & CLIs** | Unified `/mcp` (`21`-tool) cross-machine P2P / Relay | `Cursor` *(verified)*; `Mira`, `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Zed`, `Cline` *(verifying)* |
| **Desktop Chat** | **Multi-Model Desktop Apps** | Unified `/mcp` (`21`-tool default, `?profile=consumer` optional) | `ChatGPT Desktop`, `Cherry Studio`, `T3 Chat` |

## 2. Standard MCP Connection (`Streamable HTTP` / Loopback)

### Verification Status & Plan / Regional Limits

- **Direct Connect (OAuth / Remote MCP — Verified)**: `ChatGPT` *(Pro/Business/Enterprise/Desktop; custom MCP & write actions depend on plan/workspace policy)*, `Grok` *(plan & regional limits apply)*, `Perplexity` *(plan & client limits apply)*, `Notion AI` *(workspace plan & admin policy apply)*, `Gemini Enterprise` *(org plan & regional limits apply)*, `Cursor`.
- **Browser Extension Bridge (No Enterprise Plan Needed — Verified)**: `ChatGPT Web` *(incl. Free/Plus)*, `Gemini Web`, `DeepSeek`, `Doubao`.
- **MCP Connectors — Planned / In Verification (Not Yet Marked Supported)**: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` *(subject to vendor plan, workspace admin policy, and regional availability)*, plus Personal Bots & Coding ADEs (`Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Mira`, `Antigravity`, `Codex`, `Orca`, `Cline`).

For AI IDEs, ADEs, and desktop chat clients (`Cursor`, `Mira`, `ChatGPT Desktop`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline`, `Cherry Studio`), add your unified remote `/mcp` or local loopback URL to your client's `mcpServers` config:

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
- **Maximize Token Value**: Combine cursor-based `task_events` with composite `mmmux_inspect` snapshots, offload multi-choice and permission blockers to the NSH Supervisor, and keep primary chat context ultra-compact via `final_excerpt`-first inbox summaries — cutting primary-chat turns and token spend by over half.
- **No Wrapper Browser**: Standard Web Chats (`ChatGPT Web`, `Gemini Web`, `DeepSeek`, `Doubao`) stay in your real browser tabs via the Engine 2 MV3 `26.1228.22` extension (`SemiAutoDraft` default or idle-guarded `AutoSendWhenIdle`), while local IDEs (`Cursor`, `Mira`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline`) share the same `mmmuxd` 3-tier safety guard and zero-replay dedupe plane.

## 4. Composition Patterns with Local Heavy Clients (Mira / Orca / Cursor)

If you live inside a single workstation with `hc` (`herdr-core`) and a heavy local client like `Mira`, `Orca`, or `Cursor`, **you do not always need `mmmux`**. Here is an honest comparison of when single-machine `Mira + hc` suffices and what `Mira + mmmux + hc` adds:

| Dimension | Single-Machine `Mira + hc` | `Mira + mmmux + hc` |
| --- | --- | --- |
| **Single-box terminal speed** | Direct local IPC, lowest possible friction — sufficient if you never leave one machine or one client | Adds a thin zero-trust control layer; keeps direct local speed and lossless `hc` takeover |
| **Cross-AI product handoff** | Tied to `Mira`'s own thread & local view | Shared `SessionGraph`: morning mobile Bot → noon Web Gemini → evening `Mira` / `Cursor` / NSH Workbench |
| **Multi-machine permission isolation** | Broad host trust or manual SSH setup per box | Read-only default, fine-grained PAT path/tool/device scopes, `20s → 300s` approval cards & one-click Kill Switch |
| **Heterogeneous `hc`-less machines** | Requires `hc` on every target node | Unified priority plane (`hc → rex → tmux → mm-native`): onboards `tmux` VPSes and bare boxes with zero external multiplexers |
| **Proactive local Bot callback** | Polling or custom scripting required | Built-in `mm wake-hook` triggers local commands or loopback webhooks on `blocked` / `done` transitions (`<= 280B` redacted) |
| **Cross-machine topology & global supervision** | Separate per-host or bridged terminal lists | Classifies `direct_enrolled` vs. `bridged_via_hc` (`mm runtime adopt <machine>`), pinned `Needs input` radar across all devices in NSH `<Window id="main">` |

### Six Incremental Capabilities Added by `mmmux`

1. **Cross-AI Product Handoff**: Swap brains without losing hands. Every spawn injects `MMMUX_SESSION_ID`, `MMMUX_PARENT_SESSION_ID`, and `MMMUX_SOCKET` so `SessionGraph` edges preserve lineage regardless of whether a Bot, Web Chat, `Mira`, `Orca`, or `Cursor` initiated the task.
2. **Multi-Machine Fine-Grained Permission Isolation**: Scoped PATs restrict which devices, directories, and MCP tools each caller can touch, backed by `openat(O_DIRECTORY | O_NOFOLLOW)`, `env_clear()`, and monotonic `(daemon_instance_id, kill_switch_epoch)` Kill Switch enforcement.
3. **Heterogeneous `hc`-less Machine Onboarding**: Nodes with `rex`, `tmux`, or zero multiplexers (`mm-native`) appear alongside `hc` nodes inside the same radar and accept the same `mmmux_inspect`, `mm ls`, `mm send`, and `mm wait` workflows.
4. **Proactive Local Callback via `mm wake-hook`**: Layered atop `mmmuxd.sock` `graph.subscribe` and loopback SSE (`/v2/events/stream`, `Last-Event-ID` lossless resume), `mm wake-hook` invokes a local command or loopback webhook whenever a session enters `blocked` or `done` — deduplicated by `(event_id, hook_id)` with redacted `<= 280B` payloads so `Mira` or `OrcaBot` resumes without spin-polling.
5. **Cross-Machine Topology Fusion (`direct_enrolled` vs. `bridged_via_hc`)**: `mmmux_inspect`, `SessionGraph`, and NSH explicitly distinguish:
   - `direct_enrolled`: runs its own enrolled `mmmuxd` (`computer="<device>"`) with full local sandbox, PAT, and Kill Switch enforcement.
   - `bridged_via_hc`: remote host reached via a local host's `hc` bridge (`target="<machine>/<pane>"`). Run `mm runtime adopt <machine>` to promote it into a `direct_enrolled` node and eliminate dual-network fragmentation.
6. **Global `Needs input` Supervision in NSH Workbench**: `<Tray>` provides an always-on Kill Switch and badge count, while `<Window id="main">` (M2) pins `Needs input` cards across every machine and kernel (`hc` / `rex` / `tmux` / `mm-native`) above `Working` and `Done`, paired with a built-in VT escape hatch and one-click external terminal handoff.

Full M1/M2 design details live in [`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md).
