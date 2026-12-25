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

## Supported Entries & Verification Status

We separate verified support from planned/in-verification entries. Names such as `ChatGPT Dot` and `Gemini Agent` follow official brand planning and announcements; unverified items are never listed as supported.

- **Direct Connect (OAuth MCP — Verified)**: `Claude`, `Grok`, `Perplexity`, `Notion AI`, `Gemini Enterprise`, `Cursor`
- **Browser Extension Bridge (Web — Verified)**: `ChatGPT`, `Gemini Web`, `DeepSeek`, `Doubao`
- **Planned / Verification In Progress (Not Yet Marked Supported)**: `Muse`, `GrokBot`, `ChatGPT Dot`, `Gemini Agent`, `Antigravity`, `Codex` *(see [Clients & ADEs](docs/i18n/en/clients.md) for current compatibility details)*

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

## Safety by Default

- **Read-only default**: Access is scoped strictly to folders you select; system and sensitive paths are denied.
- **Approval card before writes**: File edits and commands pause for your explicit confirmation with machine, path, and action details.
- **One-click Kill Switch & activity log**: Disconnect all sessions immediately from the menu bar, with a full local audit trail.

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
