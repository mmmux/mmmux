# Self-Hosting (Cloudflare)

You can self-host `mmmux` for free using your own Cloudflare Workers Free account (no credit card required, single-device full read/write/exec support).

## 1. Deploy Your Worker

The self-hosted Worker lives in `edge/cloudflare/`:

```bash
cd edge/cloudflare
npx wrangler deploy
```

Update `OAUTH_ISSUER` in `edge/cloudflare/wrangler.toml` to match your `https://your-worker.workers.dev` origin (or your own custom domain).

### Least-Privilege Token & Optional R2 / Custom Domain

- **Bootstrap credential**: Create a scoped Cloudflare API Token with only `Workers Routes Write` and `Workers Scripts Write` permissions (kept out of browser storage; no R2 access required by default, so core install requires no payment method).
- **Zero-domain default**: Deployment uses `workers.dev` by default and does not require users to own a domain. If you later attach a Custom Domain, use a one-shot, target-zone-only `DNS Write` token and revoke it in the Cloudflare dashboard after cutover.

## 2. Connect Your Workstation

Bootstrap and pair a device against your Worker URL:

```bash
mm worker bootstrap --edge-url https://your-worker.workers.dev
mm status
```

All workstation connections dial outbound WSS to your Worker; no inbound firewall ports are opened.

## 3. Optional Managed Relay

| Mode | Devices | Tools | Relay & Storage | Cost |
| --- | --- | --- | --- | --- |
| **DIY Cloudflare Worker** | 1 (`device_rank = 1`) | Full read/write/exec | Your own Cloudflare account | Free (Workers Free tier) |
| **Hosted Relay (Free)** | 1 | Read-only (`consumer` gate) | `https://app.mmmux.com/mcp` | Free (no card required) |
| **Hosted Relay (Pro)** | Multi-device + P2P | All 20 tools (`18` + `task_events`/`task_wait`) | Managed regional relays + Wake Router | Paid subscription |

You can switch between `https://app.mmmux.com/mcp` and `diy_cloudflare` mode in extension options at any time.
