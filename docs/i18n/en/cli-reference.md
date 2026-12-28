# CLI Reference

All entrypoints resolve from one binary via `argv[0]` as defined in [`brand.toml`](../../../brand.toml) using CalVer `YY.MDD.BUILD` (`26.1228.2`).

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

- `mmmuxd serve`: Run the background daemon (IPC + WSS + P2P + 8s `hc` transition & inventory sampler)
- `mm doctor`: Run environment, `PATH`, and socket diagnostics
- `mm service status`: Inspect service ownership and LaunchAgent/systemd state
- **Full Access Mode (`--full-access` / `MMMUX_FULL_ACCESS=1`)**: Opt-in mode that lifts `sandbox-exec`, `env_clear`, workspace confinement, and per-call approval after explicit risk consent; immediately overridden if the tenant Kill Switch is engaged.

```bash
mmmuxd serve
mm doctor
mm service status
```

All three entrypoints (`mm`, `mmmux`, `mmmuxd`) dispatch directly to the unified `26.1228.2` runtime.
