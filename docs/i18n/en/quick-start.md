# Quick Start

Get `mmmux` running locally or against your own free Cloudflare Worker in under a minute.

## 1. Build or Install

Build from source with Rust:

```bash
cargo build --release
```

On macOS, package the native `mmmux.app` bundle (which links `mm`, `mmmux`, `mmmuxd`, `mmmux`, and `hm` from one binary):

```bash
node scripts/package-mmmux-macos-app.mjs --bin target/release/mmmux --out dist/mmmux.app
```

## 2. Start Local Loopback or Daemon Mode

Check runtime status or start the `mmmuxd` daemon:

```bash
mm status
mmmuxd serve
```

The daemon binds its local IPC socket at `~/.config/mmmux/mmmuxd.sock` (`0600`) and serves local loopback MCP without any external relay.

## 3. Next Steps

- Deploy your own free Cloudflare Worker: [Self-Hosting](self-hosting.md)
- Connect ChatGPT, Grok, Gemini, Perplexity, Notion AI, or Cursor: [Clients](clients.md)
- Understand the 3-tier safety guard: [Security & Privacy](security-and-privacy.md)
