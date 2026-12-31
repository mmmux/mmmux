# Quick Start

Get `mmmux` (`26.1228.34`, CalVer `YY.MDD.BUILD`) running locally or connected to your Web Chat or Cloud Bot in 30 seconds.

## 1. Install or Build

Install the prebuilt single-binary runtime on macOS or Linux:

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

## 2. Pair & Start Multi-Kernel Daemon

Pair your workstation, inspect relay RTT and CalVer build date, or run `mmmuxd` directly:

```bash
mm login
mm status
mmmuxd serve
```

The daemon binds its local IPC socket at `~/.config/mmmux/mmmuxd.sock` (`0600`) and auto-probes local kernels in priority order (`hc` → `rex` → `tmux` → `mm-native`). Even if **zero** external multiplexers are installed, the built-in `mm-native` kernel keeps sessions and commands running out of the box.

## 3. Path 1: 30-Second WebChat & Cloud Bot Funnel

1. **Native OAuth MCP (Tier 1 & Direct Tier 2)**: Point `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, or direct Web/Desktop MCP clients (`ChatGPT`, `Grok`, `Perplexity`, `Notion AI`, `Gemini Enterprise`, `Cursor`) at `https://app.mmmux.com/mcp` (or your DIY Worker `/mcp`) and approve the pairing code.
2. **Real Browser Tabs (Zero Wrapper Browser)**: For `ChatGPT Web`, `Gemini Web`, `DeepSeek`, and `Doubao`, install the Chrome MV3 `26.1228.34` extension so `[mmmux wake]` receipts flow directly into native tabs (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle`).
3. **First Read-Only Call**: Ask your AI to call `list_computers` or `mmmux_inspect`. Read-only calls run immediately inside authorized workspaces; writes and commands hold for explicit local approval (`20s` live hold → `300s` single-use ticket).

## 4. Choose Your Next Path

- **Path 2 — Heavy Local Clients (`Mira` / `Orca` / `Cursor`)**: Honest comparison of `Mira + hc` vs. `Mira + mmmux + hc`, `mm wake-hook`, and `direct_enrolled` vs. `bridged_via_hc` topology fusion: [Clients & ADEs](clients.md)
- **Path 3 — Security Whitepaper & Self-Hosting**: 3-way retention matrix (Local vs. Managed Relay vs. DIY Cloudflare): [Security & Privacy](security-and-privacy.md) · [Self-Hosting](self-hosting.md)
- **Architecture & M1/M2 Roadmap**: `SessionKernel`, `SessionGraph`, NSH neutral workbench, and 6 `mm` fallback CLI trees: [Architecture](architecture.md)
