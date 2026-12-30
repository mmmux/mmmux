# mmmux

<p align="center">
  <strong>MM MUX</strong> — <em>Not a terminal. Beyond terminal, beyond multiplexer.</em>
</p>

<p align="center">
  <a href="https://mmmux.com">mmmux.com</a> · <a href="#30-second-quick-start">quick start</a> · <a href="docs/i18n/en/quick-start.md">docs</a> · <a href="https://app.mmmux.com">cloud console</a> · <a href="https://github.com/mmmux/mmmux/releases">releases</a>
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-666666?labelColor=333333" alt="MIT license" /></a>
</p>

---

**Every AI you already use, securely connected to every machine you own.**

`mmmux` converges **N AI entry surfaces × M heterogeneous machines and kernels** (`hc → rex → tmux → mm-native`) into one zero-trust control and supervision narrow waist. Keep your existing AI subscriptions, real browser tabs, and local coding tools — **read-only by default, explicit approval before writes, proactive completion wakeups, and zero open inbound ports**, MIT-licensed and free to self-host on Cloudflare Workers.

## Four Core Pillars

1. **Any AI Shares One Live Workspace** — Dispatch from a mobile Bot in the morning, review code in Web Gemini at noon, and take over in Mira, Cursor, or NSH Workbench at night: swap brains without losing hands.
2. **Proactive Wake & Composite Snapshot** — Monotonic cursor `task_events` + composite `mmmux_inspect` + `[mmmux wake]` & `mm wake-hook` cut primary-chat turns and token spend by over half, with zero spin-polling.
3. **Zero-Trust Private Compute Guardrails** — Zero inbound ports, read-only default, explicit approval before writes (`20s → 300s`), fine-grained PAT directory/tool isolation, `<= 280B` `SecretRedactor` with zero cloud plaintext, and a one-click Kill Switch.
4. **Optional Multi-Kernel + `mm` Built-In Fallback** — Automatic priority synergy across `hc → rex → tmux → mm-native`. Install any single multiplexer you prefer — or none at all — and run out of the box.

## Three Entry Categories Working in Parallel (Not Either/Or)

`mmmux` is neither another standalone AI chat app nor a wrapper browser. All three entry tiers share the exact same workstations, `SessionGraph`, local files, and safety guardrails:

| Entry Tier | Representative Surfaces | Best For | Typical Workflow |
| --- | --- | --- | --- |
| **Tier 1 · Personal Bots**<br>*(Long-running delegation)* | `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` | Solo builders, tech leads, and multi-machine operators delegating end-to-end goals | Dispatch multi-repo work from mobile or web and receive signed HMAC `[mmmux wake]` receipts on completion or blocker — backed by native approval cards and a global Kill Switch |
| **Tier 2 · Conversational Chats**<br>*(Zero new apps, real browser tabs)* | `ChatGPT`, `Grok`, `Gemini`, `Perplexity`, `Notion AI`, `DeepSeek`, `Doubao` | Everyday subscribers, writers, analysts, and researchers — **explicitly no wrapper browser** | Connect via native OAuth 2.1 MCP or the Chrome MV3 `26.1228.22` extension bridge (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle`); start read-only and hot-unlock writes in the same chat |
| **Tier 3 · Coding ADEs**<br>*(Coding home with cross-machine reach)* | `Cursor`, `Mira`, `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline` | Engineers working across multiple computers, build boxes, and parallel worktrees | Connect to the unified `/mcp` endpoint (21-tool catalog) while passing user-owned Skills and external MCP servers through unchanged; coordinate `hc`, `rex`, `tmux`, or `mm-native` across machines |

> **History Relay & Status Grouping**: `mmmux` relays task history across connected entries and organizes parallel sessions under **`Needs input` (pinned first) / `Working` / `Done`**. Relay scope strictly follows verified connected entries — we never overclaim automatic full-history synchronization across every third-party platform.

## Layered Narrow-Waist Architecture

`mmmux` does **not** force you to replace `hc` (`herdr`), `rex`, `tmux`, or your IDE/ADE. It unites them behind one narrow waist while shipping `mm-native` as a built-in fallback when zero external multiplexers are installed:

```text
  N AI Entry Surfaces                        Zero-Trust Narrow Waist                       M Heterogeneous Machines

  +-------------------------------+
  | Tier 1 · Personal Bots        |---┐
  |   Muse / GrokBot /            |   |      +-----------------------------------+       +-------------------------+
  |   ChatGPT Dot / Gemini Agent  |   |      |               mmmux               |       | direct_enrolled         |
  +-------------------------------+   |      | OAuth 2.1 / Loopback / P2P / WSS  |------>|   own mmmuxd (mac/lin)  |
  | Tier 2 · Conversational Chats |---+----->| 3-Tier Guard · 20s->300s Tickets  |       +-------------------------+
  |   ChatGPT / Grok / Gemini /   |   |      | SessionGraph · [mmmux wake]       |       | bridged_via_hc          |
  |   Perplexity / DeepSeek       |<--+------| mm wake-hook · Kill Switch        |<------|   mm runtime adopt      |
  +-------------------------------+   |      +-----------------+-----------------+       +-------------------------+
  | Tier 3 · Coding ADEs          |---┘                        |                         | NSH Workbench           |
  |   Cursor / Mira / Orca /      |                            v                         |   <Tray> + <Window>     |
  |   Antigravity / Codex / Cline |          +-----------------------------------+       +-------------------------+
  +-------------------------------+          |  hc -> rex -> tmux -> mm-native   |
                                             | Optional Multi-Kernel + Fallback  |
                                             | Lossless Takeover · VT Hatch      |
                                             +-----------------------------------+
```

## Three Onboarding & Selection Paths

- **Path 1 · WebChat & Cloud Bot 30-Second Funnel**: Install the single-binary runtime, pair with `mm login`, and run your first read-only call from native Web Chat tabs or Cloud Bots in 30 seconds → [Quick Start](docs/i18n/en/quick-start.md)
- **Path 2 · Composing with Local Heavy Clients (`Mira` / `Orca` / `Cursor`)**: Honest side-by-side comparison of single-machine `Mira + hc` vs. `Mira + mmmux + hc` — cross-AI handoff, multi-machine PAT isolation, `hc`-less node onboarding, `mm wake-hook` proactive callbacks, `direct_enrolled` vs. `bridged_via_hc` topology fusion, and NSH `Needs input` global supervision → [Clients & ADEs](docs/i18n/en/clients.md)
- **Path 3 · Security Whitepaper, Self-Hosting & M1/M2 Roadmap**: Inspect the 3-way retention matrix (Local vs. Managed Relay vs. DIY Cloudflare), deploy free on Cloudflare Workers, and follow the M1 → M2 roadmap → [Security & Privacy](docs/i18n/en/security-and-privacy.md) · [Self-Hosting](docs/i18n/en/self-hosting.md) · [Architecture & Roadmap](docs/i18n/en/architecture.md)

## Supported Clients & Honest Verification Matrix

- **Direct Connect (OAuth 2.1 / Remote MCP — `Verified`)**: `ChatGPT` *(Pro/Business/Enterprise/Desktop; custom MCP & write actions depend on plan and workspace policy)*, `Grok` *(plan & regional limits apply)*, `Perplexity` *(plan & client limits apply)*, `Notion AI` *(workspace plan & admin policy apply)*, `Gemini Enterprise` *(org plan & regional limits apply)*, `Cursor`.
- **Browser Extension Bridge (Chrome MV3 `26.1228.22` — `Verified`)**: `ChatGPT Web` *(including Free/Plus)*, `Gemini Web`, `DeepSeek`, `Doubao` — stays in native browser tabs with zero wrapper browser.
- **MCP Connectors (`Verification In Progress`)**: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot`.
- **Personal Bots & Additional Coding ADEs (`Verification In Progress`)**: `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Mira`, `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline` *(see [Clients & ADEs](docs/i18n/en/clients.md))*.

## 30-Second Quick Start

```bash
# 1. Install the single-binary runtime (mm / mmmux / mmmuxd)
curl -fsSL https://mmmux.com/install.sh | sh

# 2. Pair this workstation and inspect live relay RTT & multi-kernel status
mm login
mm status

# 3. Run the daemon or deploy your own free Cloudflare Worker (no card required)
mmmuxd serve --cloud --workspace ~/workspace
cd edge/cloudflare && npx wrangler deploy
```

Build from source: `cargo build --release && ./target/release/mm --version`.

## Security Comparison: Local vs. Managed Relay vs. DIY Cloudflare

| Dimension | Local Device (`mmmuxd`) | Managed Cloud Relay (`app.mmmux.com`) | DIY Cloudflare Worker (`edge/cloudflare/`) |
| --- | --- | --- | --- |
| **Residency & Cost** | Your workstation only (`~/.config/mmmux/`, IPC `0600`) | Multi-region relay + OAuth 2.1 Hub (read-only free starter) | MIT open source on Cloudflare Workers Free (no card required) |
| **Cloud Content Retention** | Full local files, PTY buffers & SQLite WAL `SessionGraph` | **Zero plaintext retained** (`content_retained: false`; routing metadata + `<= 280B` redacted transitions only) | Minimal routing metadata stays in your own Durable Object account |
| **Guardrails & Topology** | `openat(O_DIRECTORY \| O_NOFOLLOW)`, `env_clear()`, `sandbox-exec`, Kill Switch | Scoped PATs (device/path/tool), approval holds, P2P rendezvous & Wake Router | Single-tenant outbound WSS (`device_rank = 1`) + full local `mmmuxd` guardrails |

## M1 → M2 Roadmap Snapshot

- **M1 (Signed-Off Architecture)**: Neutral-first design tokens (`2.2.0-neutral`: Light `#f5f6f7 / #eef0f2 / #ffffff`, Dark `#0e1012 / #14171a / #181b1f`, restrained brand green), `SessionKernel` + `SessionGraph` SQLite WAL, in-daemon `mm-native` fallback, `mm wake-hook` proactive callbacks, `direct_enrolled` vs. `bridged_via_hc` topology fusion (`mm runtime adopt`), real WSS `SupervisorActionDispatchV2`, and 6 `mm` fallback CLI trees.
- **M2 (Planned)**: `rex` Server API & `tmux -CC` + TOML screen rules, detached `mmmux-pty-sidecar` persistence, and NSH `<Window id="main">` workbench with 6 standard base components and `<Canvas>` VT terminal escape hatch.

See the signed-off specification in [`docs/architecture/multi-kernel-nsh-workbench.md`](docs/architecture/multi-kernel-nsh-workbench.md).

## Documentation

[Quick Start](docs/i18n/en/quick-start.md) · [Architecture](docs/i18n/en/architecture.md) · [Clients & ADEs](docs/i18n/en/clients.md) · [CLI Reference](docs/i18n/en/cli-reference.md) · [Browser Extension](docs/i18n/en/extension.md) · [Self-Hosting (Cloudflare)](docs/i18n/en/self-hosting.md) · [Security & Privacy](docs/i18n/en/security-and-privacy.md) · [Layout & Troubleshooting](docs/i18n/en/migration-and-troubleshooting.md) · [Engineering Postmortems](docs/postmortems/README.md)

## Development & Verification Gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
node scripts/i18n-doc-parity.mjs zh-CN
npm run build:site && npm run test:built
```

Read [`AGENTS.md`](AGENTS.md) before making changes, [`CONTRIBUTING.md`](CONTRIBUTING.md) before opening issues or PRs, and [`SECURITY.md`](SECURITY.md) to report vulnerabilities privately.

## License

[MIT](LICENSE)
