# CLI Reference

All entrypoints resolve from one binary via `argv[0]` as defined in [`brand.toml`](../../../brand.toml).

## 1. Daily Commands (`mm` / `mmmux`)

- `mm status`: Show daemon, socket, and active connection status
- `mm ls`: List enrolled devices and workspaces
- `mm login`: Authenticate or pair against your configured endpoint

```bash
mm status
mm ls
mm login
```

## 2. Daemon & Compatibility Shims

- `mmmuxd serve`: Run the background daemon (IPC + WSS + P2P)
- `mm doctor`: Run environment and migration diagnostics
- `mm service status`: Inspect service ownership and state

```bash
mmmuxd serve
mm doctor
mm service status
```

All three entrypoints (`mm`, `mmmux`, `mmmuxd`) dispatch directly to the unified v2.0 runtime.
