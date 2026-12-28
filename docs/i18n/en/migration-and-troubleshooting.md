# Layout & Troubleshooting

Inspect the standalone `mmmux` (`26.1228.2`, CalVer `YY.MDD.BUILD`) configuration layout, run diagnostics, and manage daemon services cleanly.

## 1. Standalone Configuration Layout

On first run, `mm` and `mmmuxd` initialize `~/.config/mmmux/` (mode-`0700` state/config directory and mode-`0600` `mmmuxd.sock` IPC socket). All local guard policies, device identities, `events.db` SQLite WAL ledger, and runtime credentials remain confined inside `~/.config/mmmux/`.

## 2. Diagnostics & Rollback

```bash
mm status
mm doctor
mm service status
mm service rollback
```

- If an external agent host backend is not attached during headless `mmmuxd serve`, `dispatch_agent` intentionally fails closed with `backend_unavailable` (while `hc` CLI adapter supports both `hc ls --json` and `hc get --json` object `status` envelopes).
- If Full Access Mode was enabled and you need immediate lockdown, trigger the tenant Kill Switch in the Web Console or Tray to revoke host-wide execution immediately.
