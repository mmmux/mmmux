# Self-Hosting (Cloudflare)

You can self-host `mmmux` for free using your own Cloudflare Workers Free account (no payment method required, single-device full read/write/exec support).

## 1. Deploy Your Worker

The self-hosted Worker lives in `edge/cloudflare/`:

```bash
cd edge/cloudflare
npx wrangler deploy
```

Update `OAUTH_ISSUER` in `edge/cloudflare/wrangler.toml` to match your `https://your-worker.workers.dev` origin (or your own Custom Domain).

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

## 3. Deployment Modes Comparison

| Mode | Devices | Tools | Relay & Storage | Notes |
| --- | --- | --- | --- | --- |
| **DIY Cloudflare Worker** | 1 (`device_rank = 1`) | Full read/write/exec | Your own Cloudflare account | Free (Cloudflare Workers Free tier, no payment method) |
| **Hosted Relay (Free Starter)** | 1 | Read-only (`consumer` gate) | `https://app.mmmux.com/mcp` | Zero-plaintext routing, no card required |
| **Hosted Relay (Expanded)** | Multi-device + P2P | All 25 tools including `mmmux_tell`, `task_events`, and `task_wait` | Managed regional relays + Wake Router | Managed cloud tier |

You can switch between `https://app.mmmux.com/mcp` and `diy_cloudflare` mode in extension options at any time. For the full 3-column security and data-residency matrix (Local vs. Managed Relay vs. DIY Cloudflare), see [Security & Privacy](security-and-privacy.md).
