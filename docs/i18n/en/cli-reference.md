# CLI Reference

All entrypoints resolve from one binary via `argv[0]` as defined in [`brand.toml`](../../../brand.toml) using CalVer `YY.MDD.BUILD` (`26.1228.35`).

## 1. Daily Commands (`mm` / `mmmux`)

- `mm status`: Show daemon status, CalVer build date, `rtt=<n>ms`, `full_access`, socket path, and active connection state
- `mm ls`: List enrolled devices and authorized workspaces
- `mm login`: Authenticate or pair against your configured endpoint (`https://app.mmmux.com` or your DIY Worker)

```bash
mm status
mm ls
mm login
```

## 2. Daemon, Full Access & Service Control

- `mmmuxd serve`: Run the background daemon (IPC + WSS + P2P + transition & inventory sampler)
- `mm doctor`: Run environment, `PATH`, and socket diagnostics
- `mm service status`: Inspect service ownership and LaunchAgent/systemd state
- **Full Access Mode (`--full-access` / `MMMUX_FULL_ACCESS=1`)**: Opt-in mode that lifts `sandbox-exec`, `env_clear`, workspace confinement, and per-call approval after explicit risk consent; immediately overridden if the tenant Kill Switch is engaged.

```bash
mmmuxd serve
mm doctor
mm service status
```

All three entrypoints (`mm`, `mmmux`, `mmmuxd`) dispatch directly to the unified `26.1228.35` runtime.

## 3. Multi-Kernel & Zero-Multiplexer Fallback CLI Trees (M1 / M2 Spec)

The signed-off M1/M2 specification ([`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md)) defines 6 fallback subcommand trees that operate even when **zero** external multiplexers (`hc`, `rex`, `tmux`) are installed:

| Tree | Subcommands & Scope |
| --- | --- |
| `1. mm doctor` | `mm doctor [--json] [--fix]` — checks `mmmuxd.sock`, kernels (`hc`/`rex`/`tmux`/`mm_native`), Agent CLIs, `openat` sandbox, extension bridge, and relay reachability |
| `2. mm runtime` | `check`, `install <hc\|rex\|tmux>`, `upgrade <hc\|rex\|tmux\|all>`, `adopt <hc-machine>` (promotes `bridged_via_hc` → `direct_enrolled`); companions: `mm upgrade` and `mm wake-hook <list\|add\|remove\|test>` |
| `3. mm exec` | `mm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]` — synchronous sandboxed execution via `mmmuxd` |
| `4. mm command` | `start`, `list [--active\|--all]`, `read <exec_id> [--offset <n>] [--tail <lines>] [--follow]`, `kill <exec_id> [--signal <sig>]` — backed by `mmmux_exec_*` & SQLite ledger |
| `5. mm skill` | `list`, `load <name> [--raw]`, `install <name\|path\|url>`, `sync [--target <codex\|agy\|claude\|opencode\|pi\|all>]` |
| `6. Session orchestration` | Kernel-agnostic across `hc` / `rex` / `tmux` / `mm_native`: `ls [--state needs-input]`, `spawn [--kernel auto]`, `send [--queue]`, `wait [--until done\|blocked\|any]`, `attach [--write\|--read-only]`, `stop [--force]`, `graph [--format tree\|json\|dot]` |
