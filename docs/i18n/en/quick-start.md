# Quick Start

Get `mmmux` (`26.1228.2`, CalVer `YY.MDD.BUILD`) running locally or connected to your AI client in under a minute.

## 1. Build or Install

Install the prebuilt release binary on macOS or Linux:

```bash
curl -fsSL https://mmmux.com/install.sh | sh
```

Or build from source with Rust:

```bash
cargo build --release
```

On macOS, package the native `mmmux.app` bundle (which links `mm`, `mmmux`, and `mmmuxd` from one binary):

```bash
node scripts/package-mmmux-macos-app.mjs --bin target/release/mmmux --out dist/mmmux.app
```

## 2. Start Local Loopback or Daemon Mode

Check runtime status (including CalVer build date and live relay `rtt`) or start the `mmmuxd` daemon:

```bash
mm status
mmmuxd serve
```

The daemon binds its local IPC socket at `~/.config/mmmux/mmmuxd.sock` (`0600`), auto-probes local `hc` / `rex` / `tmux` backends, and reports live workstation inventory (`workspaces`, `runtimes`, `hc_terminals`) when paired.

## 3. Next Steps

- **4-Bucket Client Support**: Connect Cloud Autonomous Agents (Gemini, Claude, ChatGPT, Grok), Turn-Based Web Chat (Engine 2 Chrome MV3 extension), Local IDE/CLI MCP clients (Cursor, Antigravity, Trae, Cline, Claude Code, Codex), or Self-Hosted Cloudflare Workers: [Clients](clients.md)
- Deploy your own free Cloudflare Worker: [Self-Hosting](self-hosting.md)
- Understand the 3-tier safety guard and Full Access Mode boundaries: [Security & Privacy](security-and-privacy.md)
