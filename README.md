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

**Three entry types on the left, one routing chain in the middle, all your machines on the right.**

Let the AI chats, personal bots, and coding ADEs you already use operate your own computers — read-only by default, explicit approval before writes, message-history relay across connected entries, free & self-hostable with zero open inbound ports.

## Three Entry Categories (Parallel, Not Either/Or)

The same person uses all three in one day: a **Personal Bot** checks status and dispatches tasks in the morning, a **Conversational Chat** reviews drafts and spreadsheets during the day, and a **Coding ADE** edits code and deploys to a VPS at night — all pointing at the same machines, the same local files, and relayed task history.

| Category | Representatives | Best For | Typical Scenarios |
|---|---|---|---|
| **1. Personal Bot** *(Long-term delegation)* | `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent` | Solo builders, managers, multi-machine users delegating end-to-end goals | Track progress & verify deliverables, patrol servers/nodes, dispatch across machines & report back (approval card, Kill Switch & activity log matter most here) |
| **2. Conversational Chat** *(Zero new apps)* | `Grok`, `ChatGPT`, `Gemini`, `Perplexity`, `Notion AI` | Everyday users, writers, students, ops, researchers already paying for chat | Read full local drafts, organize spreadsheets into reports, cross-check files with multiple models — free read-only first, hot-unlock writes when needed |
| **3. Coding ADE** *(Cross-machine reach)* | `Cursor`, `Antigravity`, `Codex` | Developers & small teams working across multiple machines and parallel branches | Drive VPS tests & deployments from local ADE, inspect server logs while coding locally, keep long jobs alive in `herdr`/`tmux` panes *(complements ADEs — does not replace diff/worktree/editor UX)* |

> **3-Tier Entry Ladder (`Tier 1` Personal Bots · `Tier 2` Conversational Chats · `Tier 3` Coding ADEs), Wake Router (`[mmmux wake]`), and No Wrapper Browser**: Web chats stay in real browser tabs with zero wrapper browser.

> **History Relay & Multi-Chat Parallelism**: `mmmux` implements message-history relay so you can switch chats or run multiple chats in parallel without repeating context (`Needs input` / `Working` / `Done` status grouping keeps parallel work clear). Relay scope follows verified connected entries — we do not overclaim automatic full-history sync across every platform.

## Architecture Flow (Works With `herdr` / `rex` / `tmux`)

`mmmux` does **not** replace `tmux`, `herdr`, `rex`, or your ADE/IDE. They work together as complementary layers:

```text
  Left: 3 Entry Categories                Middle: Routing & Execution               Right: Your Machines

  +-------------------------------+
  | 1. Personal Bot               |---┐
  |    Muse / GrokBot /           |   |      +---------------------------------+       +--------------------+
  |    ChatGPT Dot / Gemini Agent |   |      |             mmmux               |       | Dev Computer       |
  +-------------------------------+   |      | Dispatch · Auth · Approval Card |------>|  (Dev Mac / Linux) |
  | 2. Conversational Chat        |---+----->| History Relay · Kill Switch     |       +--------------------+
  |    Grok / ChatGPT / Gemini /  |   |      +----------------+----------------+       | Office Computer    |
  |    Perplexity / Notion AI     |<--+------                 |                |<------|  (Work PC / Laptop)|
  +-------------------------------+   |                       v                |       +--------------------+
  | 3. Coding ADE                 |---┘      +---------------------------------+       | Cloud Server / VPS |
  |    Cursor / Antigravity /     |          |       herdr / rex / tmux        |       |  (Long Jobs)       |
  |    Codex                      |          | Execution Substrate (Complementary)     +--------------------+
  +-------------------------------+          | Pane Persistence · Working/Done/Blocked
                                             | Real Terminal Escape Hatch      |
                                             +---------------------------------+
```

## Honest Comparison & Boundaries

| Layer | Multiplexing Axis | Where It Lives | Relationship with `mmmux` |
|---|---|---|---|
| `tmux` / `herdr` / `rex` | Terminal sessions, agent panes, background jobs | In-terminal TUI or native terminal app | **Complementary execution substrate** — keeps long jobs and panes alive beneath `mmmux` |
| IDEs / ADEs (`Cursor`, `Orca`, `T3 Code`, etc.) | Code editing, line-by-line diff review, worktrees | Dedicated desktop coding workbench | **Complementary coding home** — `mmmux` adds cross-machine reach and cross-entry relay without replacing editor UX |
| **`mmmux`** | **3 entry types (Bot / Chat / ADE) × all your machines** | **The chats, bots, and ADEs you already use** | **Dispatch, approval, message-history relay, seamless chat switching & parallel multi-chat** *(relay scope follows verified connected entries — no overclaiming universal platform history sync)* |

## Supported Entries & Verification Status

We separate verified support from planned/in-verification entries and note vendor plan, workspace-permission, and regional limits honestly. Names such as `ChatGPT Dot` and `Gemini Agent` follow official brand planning and announcements; unverified items are never listed as supported.

- **Direct Connect (OAuth / Remote MCP — Verified)**: `ChatGPT` *(Pro/Business/Enterprise/Desktop; write actions & custom MCP plugins depend on plan/workspace policy)*, `Grok` *(plan & regional limits apply)*, `Perplexity` *(plan & client limits apply)*, `Notion AI` *(workspace plan & admin policy apply)*, `Gemini Enterprise` *(org plan & regional limits apply)*, `Cursor`
- **Browser Extension Bridge (Web — Verified)**: `ChatGPT Web` *(works on Free/Plus without enterprise MCP setup)*, `Gemini Web`, `DeepSeek`, `Doubao`
- **MCP Connectors — Planned / Verification In Progress (Not Yet Marked Supported)**: `Mistral Le Chat`, `Manus`, `Microsoft Copilot Studio`, `Slackbot` *(all support or expose MCP connector workflows subject to vendor plan, workspace admin policy, and regional availability; currently undergoing item-by-item verification)*
- **Personal Bots & Coding ADEs — Planned / Verification In Progress**: `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Antigravity`, `Codex` *(see [Clients & ADEs](docs/i18n/en/clients.md) for current compatibility details)*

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

## Safety & Privacy (End-to-End Encryption & Honest Boundaries)

**Plain-language promise:** *Your data is only for you and the AI you authorize — the middle channel carries unreadable ciphertext and stores zero plaintext in the cloud.*

### Implementation Status (Verified Against Code)

- **Zero cloud plaintext retention (`Implemented`)**: Files stay on your own machines; cloud audit, onboarding telemetry, and wake events enforce zero-plaintext validation (rejecting raw paths, file contents, or tokens), and relays do not persist file contents, commands, message history, or tool outputs.
- **Ed25519 mutual identity + mandatory TLS/WSS + P2P direct first (`Implemented`)**: Peers verify identity with `Ed25519` (`verify_strict`) and ephemeral 32-byte session nonces, prefer direct user-space UDP P2P when reachable, and forbid plaintext `ws://` for non-loopback relays.
- **Application-layer E2E ciphertext relay (`In Progress — protocol contract landed`)**: Keys stay exclusively between user devices and authorized client entries so cloud relays forward opaque ciphertext without holding decryption keys. Wire contracts (`EncryptedEnvelope` and `noise_pubkey`) are landed; full Noise/AEAD payload encryption across all client-to-device paths is actively being completed and is not claimed as globally active before rollout.
- **Local guardrails (`Implemented`)**: Read-only by default on selected folders, explicit approval card before writes/commands, one-click menu-bar Kill Switch, and local activity log.

### Honest Boundaries (What Is Still Visible or Outside E2E)

- **Metadata still visible to the middle channel**: Device online status, connection timestamps, traffic volume/timing, routing device IDs, and account/subscription status.
- **Outside E2E scope**: (1) The AI entry you explicitly authorize sees the content it requests and receives; (2) local activity logs stored on your target device; (3) third-party hosted OAuth MCP gateways (standard cloud MCP over HTTPS requires TLS termination at the gateway to route tool calls — in-memory pass-through with zero plaintext persistence, not cryptographic relay-blind E2E).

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
