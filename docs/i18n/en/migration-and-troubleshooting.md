# Layout & Troubleshooting

Inspect the standalone `mmmux` `2.0` configuration layout, run diagnostics, and manage daemon services cleanly.

## 1. Standalone Configuration Layout

On first run, `mm` and `mmmuxd` initialize `~/.config/mmmux/` (mode-`0700` state/config directory and mode-`0600` `mmmuxd.sock` IPC socket). All local guard policies, device identities, and runtime credentials remain confined inside `~/.config/mmmux/`.

## 2. Diagnostics & Rollback

```bash
mm status
mm doctor
mm service status
mm service rollback
```

If an external agent host backend is not attached during headless `mmmuxd serve`, `dispatch_agent` intentionally fails closed with `backend_unavailable`.
