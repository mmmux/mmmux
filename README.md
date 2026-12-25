# mmmux

<p align="center">
  <strong>MM MUX</strong> — <em>Not a terminal. Beyond terminal, beyond multiplexer.</em>
</p>

<p align="center">
  <a href="https://mmmux.com">mmmux.com</a> · <a href="#quick-start">quick start</a> · <a href="docs/i18n/en/quick-start.md">docs</a> · <a href="https://github.com/mmmux/mmmux/releases">releases</a>
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-666666?labelColor=333333" alt="MIT license" /></a>
</p>

---

**Connect any MCP-capable cloud agent, chat app, AI IDE, or ADE to your own machines — free, self-hostable, and inbound-closed.**

- **Golden Paradigm — Cloud Primary Agent + `mmmux` + Local Coding Agents**: Let your cloud orchestrator brain (**Gemini Agent**, **Claude / Claude Duet**, **ChatGPT Dots**, **Grokbot**, **Muse**) plan, dispatch, and arbitrate across mobile or web, while `mmmux` orchestrates local compute and pushes `[mmmux wake]` receipts back without polling.
- **3-Tier Entry Ladder**:
  1. **Tier 1 · Autonomous Cloud Agents & Bots (Recommended Primary)**: `Gemini Agent`, `Claude / Claude Duet`, `ChatGPT Dots`, `Grokbot`, `Muse` via Engine 1 OAuth 2.1 MCP + Webhook Wake + Desktop Supervisor.
  2. **Tier 2 · Standard Turn-Based Web Chat**: `ChatGPT`, `Claude`, `Gemini`, `DeepSeek`, `Grok` via Engine 2 Chrome MV3 Extension (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle` DOM receipt injection) + Desktop Supervisor — **no wrapper-browser route**.
  3. **Tier 3 · Local IDEs, ADEs & CLIs**: `Cursor`, `Claude Code`, `Codex`, `Antigravity`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB` via Pro `18`-tool cross-machine P2P / Relay (see [Clients & ADEs](docs/i18n/en/clients.md)).
- **Maximize Token Value**: Cloud brain handles architecture and arbitration; local agents execute and cross-audit in parallel; compact inbox, `[mmmux wake]`, and in-tray/supervisor blocker resolution eliminate spin-polling context burn.
- **Free & self-hostable out of the box** — Run locally over loopback MCP, or deploy your own free Cloudflare Worker (`edge/cloudflare`) with zero open inbound ports.
- **One Rust binary, multi-call entrypoints** — `mm` / `mmmux` CLI, `mmmuxd` background daemon, and native macOS `mmmux.app` tray (`NSH`) over tun-less UDP P2P (`zero utun` / `zero WinTun`) and a deterministic 3-tier safety guard.

---

## Architecture Flow (Works With `herdr` / `rex` / `tmux`)

`mmmux` does **not** replace your terminal multiplexer (`tmux` / `herdr` / `rex`) or your IDE. They work together as complementary layers:

```text
  Supported Chat Agents                  Routing & Execution Layers               Your Computers
  (OAuth MCP + Web Bridge)
  +-------------------------+           +-----------------------------+          +----------------------+
  | Muse                    |           |            mmmux            |          | Dev Mac / Linux      |
  | GrokBot                 | --------> |  Model x Machine Routing    | -------> |   (Dev Workstation)  |
  | Gemini                  |   chat    |  Read-Only Default          |  scoped  +----------------------+
  | Claude / ChatGPT / ...  | <-------- |  Write Approval + Kill Sw.  | <------- | Work PC / Laptop     |
  +-------------------------+  receipt  +--------------+--------------+  status  |   (Office Machine)   |
   * Direct: Claude, Grok,                             |                         +----------------------+
     Perplexity, Notion,                               v                         | Cloud Server / VPS   |
     Gemini Enterprise, Cursor          +-----------------------------+          |   (Long-Running Jobs)|
   * Bridge: ChatGPT, Gemini            |     herdr / rex / tmux      |          +----------------------+
     Web, DeepSeek, Doubao              |  Execution Substrate        |
                                        |  Pane Persistence & State   |
                                        |  Real Terminal Escape Hatch |
                                        +-----------------------------+
```

- **Left (Supported Chat Agents)**: Start from the AI chats you already pay for — bounded to our verified Direct Connect (OAuth MCP) and Browser Extension Bridge list.
- **Middle (`mmmux` + `herdr / rex / tmux`)**: `mmmux` is the **routing and approval layer** (which chat reaches which machine, read-only by default, explicit approval card on writes/commands, one-click Kill Switch). Underneath, `tmux`, `herdr`, and `rex` remain the **execution substrate** (long-running session persistence, pane state awareness, and full interactive terminal escape hatch).
- **Right (Your Devices)**: Files and local state stay on your own Dev Mac, Work PC, and VPS — switch machines or chats and continue directly on the real files on disk.

## Quick Start

Run locally or with your own Cloudflare Worker (free, no credit card):

```bash
# 1. Build or install the native binary
cargo build --release

# 2. Check status or start the background daemon
mm status
mmmuxd serve
```

- **Local / loopback**: Point your local MCP client at `mmmuxd` directly.
- **Remote / multi-machine (self-hosted)**: Deploy [`edge/cloudflare`](edge/cloudflare/README.md) to your own Cloudflare Workers Free account and enroll workstations with outbound WSS (`zero open inbound ports`).
- **Managed relay (optional)**: You can also connect via an external hosted relay such as [`mmmux.com`](https://mmmux.com).

## Docs

[Quick Start](docs/i18n/en/quick-start.md) · [Architecture](docs/i18n/en/architecture.md) · [Self-Hosting (Cloudflare)](docs/i18n/en/self-hosting.md) · [Clients](docs/i18n/en/clients.md) · [Browser Extension](docs/i18n/en/extension.md) · [CLI Reference](docs/i18n/en/cli-reference.md) · [Security & Privacy](docs/i18n/en/security-and-privacy.md) · [Migration & Troubleshooting](docs/i18n/en/migration-and-troubleshooting.md)

## Development

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

Read [`AGENTS.md`](AGENTS.md) before making changes and [`CONTRIBUTING.md`](CONTRIBUTING.md) before opening issues or PRs.

## License

[MIT](LICENSE)
