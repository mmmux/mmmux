# Middleware Backends (`hc` / `rex` / `tmux` / `direct_model_future`)

`mmmux` treats `herdr` (`hc`), `rex`, and `tmux` as peer terminal backend adapters behind one unified `SessionStream` and `BackendAdapterKind` contract (`crates/mmmux-proto/src/orchestration.rs`).

## Capability Normalization Matrix

| Backend | Native Strengths | `mmmux` Middleware Gap-Fillers |
| --- | --- | --- |
| `hc` (Herdr Core) | Structured pane IPC, `<hc from="...">` peer routing, native Herdr tabs | Encrypted cross-network Relay/P2P, `/supervisor` Decision Gate cards, Auto-Continue, zero-plaintext audit |
| `rex` | Persistent session tree, fast local PTY multiplexing | Unified `SessionStream`, `/runtimes` non-destructive takeover, Kill Switch & Tier 1–3 guardrails |
| `tmux` | Ubiquitous headless Unix panes, attach/capture compatibility | ANSI-stripped structured event stream, queued follow-ups, remote MCP dispatch |
| `direct_model_future` | Future BYOK or subscription-credit direct streaming without TUI | Reuses identical `SessionStream`, Decision Gate, and guardrail UI components |

## Non-Destructive Takeover

- Attaching `mmmux` via `/runtimes` or `mm` adopts existing `hc`, `rex`, and `tmux` panes in place without killing running processes.
- `SessionStream` strips raw ANSI escape sequences at the `mmmuxd` boundary before emitting `Command`, `Diff`, `DecisionGate`, `Status`, or `FinalExcerpt` events.
