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

**Connect the Personal Bots, Conversational Chats, and Coding ADEs you already use to every computer and server you own.**

Keep your existing AI subscriptions and real browser tabs — **read-only by default, explicit approval before writes, zero-polling completion wakeups, and relayed task context**, MIT-licensed, free to self-host on Cloudflare Workers, with zero open inbound ports.

## Three Entry Categories Working in Parallel (Not Either/Or)

`mmmux` is neither another standalone AI chat app nor a wrapper browser. One person can use all three entry surfaces across a single day — a **Personal Bot** patrols nodes and dispatches tasks in the morning, a **Conversational Chat** reviews local drafts and spreadsheets in native browser tabs at noon, and a **Coding ADE** edits code and ships builds across machines at night — sharing the exact same workstations, local files, and safety guardrails:

| Entry Tier | Representative Surfaces | Best For | Typical Workflow |
| --- | --- | --- | --- |
| **Tier 1 · Personal Bots**<br>*(Long-running delegation)* | `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` | Solo builders, tech leads, and multi-machine operators delegating end-to-end goals | Dispatch multi-repo work from mobile or web and receive signed HMAC `[mmmux wake]` receipts on completion or blocker — backed by native approval cards and a global Kill Switch |
| **Tier 2 · Conversational Chats**<br>*(Zero new apps, real browser tabs)* | `ChatGPT`, `Grok`, `Gemini`, `Perplexity`, `Notion AI`, `DeepSeek`, `Doubao` | Everyday subscribers, writers, analysts, and researchers — **explicitly no wrapper browser** | Connect via native OAuth 2.1 MCP or the Chrome MV3 Extension bridge (`SemiAutoDraft` default / idle-guarded `AutoSendWhenIdle`); start free in read-only mode and hot-unlock writes in the same chat |
| **Tier 3 · Coding ADEs**<br>*(Coding home with cross-machine reach)* | `Cursor`, `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline` | Engineers working across multiple computers, build boxes, and parallel worktrees | Connect to the unified `/mcp` endpoint with the full 20-tool catalog while passing user-owned Skills and external MCP servers through unchanged; offload heavy builds to remote machines and keep jobs alive in `hc`/`rex`/`tmux` |

> **History Relay & Status Grouping**: `mmmux` relays task history across connected entries and organizes parallel sessions under **`Needs input` (pinned first) / `Working` / `Done`**. Relay scope strictly follows verified connected entries — we never overclaim automatic full-history synchronization across every third-party platform.

## Layered Architecture: Complementary Middleware Above `herdr (hc)` / `rex` / `tmux`

`mmmux` does **not** replace `tmux`, `herdr`, `rex`, or your IDE/ADE. They work together as complementary layers:

```text
  AI Surfaces You Already Use             Guardrails, Wake & Control Plane           Your Machines

  +-------------------------------+
  | Tier 1 · Personal Bots        |---┐
  |   Muse / GrokBot /            |   |      +-----------------------------------+       +----------------------+
  |   ChatGPT Dot / Gemini Agent  |   |      |               mmmux               |       | Dev Workstation      |
  +-------------------------------+   |      | OAuth 2.1 / Loopback / P2P / WSS  |------>|  (macOS / Linux)     |
  | Tier 2 · Conversational Chats |---+----->| 3-Tier Guard · 20s->300s Tickets  |       +----------------------+
  |   ChatGPT / Grok / Gemini /   |   |      | 3-Layer Event Bus · [mmmux wake]  |       | Office Laptop / PC   |
  |   Perplexity / DeepSeek       |<--+------| Global One-Click Kill Switch      |<------|  (macOS / Windows)   |
  +-------------------------------+   |      +-----------------+-----------------+       +----------------------+
  | Tier 3 · Coding ADEs          |---┘                        |                         | Build Host / VPS     |
  |   Cursor / Antigravity /      |                            v                         |  (CI & Deployments)  |
  |   Codex / Cline / Orca        |          +-----------------------------------+       +----------------------+
  +-------------------------------+          |        hc (Herdr) / rex / tmux    |
                                             | Local Execution Substrate         |
                                             | Pane Persistence · Real Terminal  |
                                             +-----------------------------------+
```

| Layer | What It Multiplexes | Where You Interact | Relationship with `mmmux` |
| --- | --- | --- | --- |
| `hc` / `rex` / `tmux` | Persistent PTY sessions, coding agent panes, background jobs | In-terminal TUI or native terminal app | **Complementary execution substrate** — keeps panes alive and provides a direct terminal escape hatch beneath `mmmux` |
| `Cursor` / `Orca` / `T3 Code`, etc. | Code editing, line-by-line diff review, local Git worktrees | Dedicated desktop coding workbench | **Complementary coding home** — keeps rich editor UX intact while `mmmux` adds cross-machine reach and cross-entry handoff |
| **`mmmux` + Supervisor (`/supervisor`)** | **3 AI entry tiers × all your machines, approvals & wakeups** | **Your existing AI + Menu-Bar Tray / Web Supervisor** | **Intentionally not a second LLM chat box** — acts as a Local Agent Supervisor & Correction Copilot (one-click blocker cards, mid-flight steer, `Auto-Continue`, and queued follow-ups) |

## Core Engineering Highlights

- **Adaptive MCP Tool Profiles**:
  - **Consumer Profile (8 tools, default `/mcp`)**: 5 zero-friction read-only tools (`list_computers`, `browse_files`, `read_files`, `task_events`, `task_wait`) + 3 guarded action tools (`write_file`, `run_command`, `dispatch_agent`).
  - **Full 20-Tool Catalog (default `/mcp`)**: Deterministic filesystem & patch tools (`mmmux_fs_*`), structured Git (`mmmux_git`), process sessions (`mmmux_exec*`), embedded orchestration skill (`mmmux_skill`), and native `hc` terminal orchestration (`mmmux_inspect`, `mmmux_methods`, `mmmux_since`, `mmmux_prompt`, `mmmux_call`), plus `task_events` / `task_wait`. Compact 8-tool facade (`?profile=consumer`) remains available when explicitly needed.
- **Three-Layer Task Event Backbone & Zero Spin-Polling**: `mmmuxd` records real state transitions (`working -> done | blocked | failed | idle`) into a local SQLite ledger, strips secrets via a `<= 280`-byte `SecretRedactor`, and uplifts them to a monotonic per-tenant `cloud_cursor` stream — waking Web Chats via Extension DOM drafts, Desktop via native Tray, Bots via signed Webhooks, and webhook-less cloud models via bounded `task_wait` long-polling.
- **Single Multi-Call Binary & Date-Readable CalVer (`vYY.MDD.BUILD`)**: One native binary dispatches `mm`, `mmmux`, `mmmuxd`, and macOS `mmmux.app` via `argv[0]`. Releases use SemVer- and Chrome-Web-Store-compatible date versions (e.g. `v26.1228.2` = 2026-12-28 build #2; Jan–Sep omit leading zeros as 3-digit `MDD` like `v27.105.1`), making version age drift across workstations immediately readable in `mm status` and `/devices`.

## Supported Clients & Honest Verification Matrix

We strictly separate verified integrations from entries currently undergoing verification and state vendor plan, workspace-admin, and regional limits up front:

- **Direct Connect (OAuth 2.1 / Remote MCP — `Verified`)**: `ChatGPT` *(Pro/Business/Enterprise/Desktop; custom MCP & write actions depend on plan and workspace policy)*, `Grok` *(plan & regional limits apply)*, `Perplexity` *(plan & client limits apply)*, `Notion AI` *(workspace plan & admin policy apply)*, `Gemini Enterprise` *(org plan & regional limits apply)*, `Cursor`.
- **Browser Extension Bridge (Chrome MV3 — `Verified`)**: `ChatGPT Web` *(including Free/Plus without enterprise MCP setup)*, `Gemini Web`, `DeepSeek`, `Doubao` — stays in native browser tabs with zero wrapper browser.
- **MCP Connectors (`Verification In Progress`)**: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` *(connector-capable platforms undergoing plan/admin matrix verification; not marked supported prior to pass)*.
- **Personal Bots & Additional Coding ADEs (`Verification In Progress`)**: `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Antigravity`, `Codex`, `Trae`, `Qoder`, `Orca`, `T3 Code`, `BB`, `Cline` *(see [Clients & ADEs](docs/i18n/en/clients.md))*.

## 30-Second Quick Start

### Option A: One-Line Install & Pair (Recommended)

```bash
# 1. Install the single-binary runtime (mm / mmmux / mmmuxd)
curl -fsSL https://mmmux.com/install.sh | sh

# 2. Pair this workstation and inspect live relay RTT & status
mm login
mm status

# 3. Print ready-to-paste MCP client config or run the daemon for a workspace
mm mcp --workspace ~/workspace --print-config
mmmuxd serve --cloud --workspace ~/workspace
```

Daily commands: `mm computers` (list enrolled machines), `mm guard list` / `mm guard approve <id>` (CLI approvals), `mm pause` / `mm resume` (local pause & resume), and `mm doctor` (diagnostics).

### Option B: Free Self-Hosted Cloudflare Worker (No Credit Card)

```bash
cd edge/cloudflare
npx wrangler deploy
```

Deploys directly to `workers.dev` on Cloudflare Workers Free (no custom domain or payment card required, unlocking full single-tenant read/write/exec). See [Self-Hosting (Cloudflare)](docs/i18n/en/self-hosting.md).

### Option C: Build From Source

```bash
cargo build --release
./target/release/mm --version
```

## Safety Guardrails, Hosting Comparison & Privacy Boundaries

**Plain-language promise:** *Your files and code stay on your own machines; local sandboxing is on by default, and the cloud retains zero file or prompt plaintext.*

### 1. Default 3-Tier Sandboxed Mode vs. Consented Full Access Mode

- **Default 3-Tier Sandboxed Mode (Active Out of the Box)**: Workspace file operations traverse root-to-leaf `openat(O_DIRECTORY | O_NOFOLLOW)` descriptors with parent `(dev, ino)` locks against symlink/TOCTOU escapes; subprocesses run with `env_clear()`, isolated `0700` temp dirs, process-group isolation, and macOS `/usr/bin/sandbox-exec` containment. Out-of-scope or mutating actions pause on a native approval card (**`20s` live hold → `300s` single-use canonical-args `approval_id` ticket** via `mmmux://guard?approval_id=...`).
- **Explicit Consented Full Access Mode (Human Opt-In Only)**: Unsandboxed host execution with automatic user toolchain `PATH` augmentation is unlocked **only** when a human explicitly accepts the risk disclosure and types `ENABLE FULL ACCESS` in the Web Console (or passes `--full-access --i-accept-full-access-risk` locally). **Engaging the Kill Switch, clicking Revoke All Trust, or downgrading plans immediately strips `full_host_access` across all online devices via `EntitlementPushV2`.**

### 2. Managed Cloud Relay vs. DIY Cloudflare Worker

| Dimension | Managed Cloud (`app.mmmux.com`) | DIY Self-Hosted (`edge/cloudflare/`) |
| --- | --- | --- |
| **Cost & Setup** | Free Starter (1 device, read-only) · Personal & Pro tiers (up to 5 devices + PAT + Webhooks) | **`$0`** on your own Cloudflare Workers Free account (no credit card required) |
| **Write & Exec Gate** | Read-only free; hot-unlock writes & exec in the same session on Personal/Pro | Full single-tenant write & exec free (still protected by local `mmmuxd` guardrails) |
| **P2P & Active Push** | Multi-region relay, tun-less UDP P2P rendezvous, live SSE/WS stream & signed Webhook Wake | Single-tenant outbound WSS to your Worker; no hosted multi-region P2P rendezvous or cloud Webhook push |
| **Cloud Data Retention** | **Zero file, diff, command, or prompt bodies retained** (routing/billing metadata + `<=280B` redacted task transitions) | All routing metadata stays inside your own Cloudflare Durable Object account |

### 3. Encryption Status & Honest Boundaries

- **Implemented Today**: Zero cloud content retention enforcement, mutual `Ed25519` (`verify_strict`) identity verification with 32-byte session nonces, mandatory TLS/`wss://`, unprivileged user-space UDP P2P probing, and 5-tuple cross-transport mutation deduplication (`PostSendUnknownFailClosed`).
- **In Progress (Wire Contract Landed)**: Application-layer end-to-end ciphertext envelopes (`EncryptedEnvelope` and `noise_pubkey`) are landed in `mmmux-proto`; full Noise/AEAD payload encryption across all client-to-device paths is not claimed as globally active until end-to-end rollout completes.
- **Outside E2E Scope**: (1) The AI model you explicitly authorize sees the tool inputs/outputs it exchanges with your machine; (2) local audit ledgers stored inside `~/.config/mmmux/` on your own workstation; (3) standard cloud OAuth MCP connectors terminating HTTPS at `/mcp` require in-memory JSON-RPC routing at the gateway (zero disk retention, distinct from relay-blind device-to-device ciphertext); (4) transport metadata (device IDs, online timestamps, byte counts, and RTT latency) remains visible to the routing layer.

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
