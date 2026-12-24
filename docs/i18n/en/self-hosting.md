# Self-Hosting (Cloudflare)

You can self-host `mmmux` for free using your own Cloudflare Workers Free account (no credit card required, full read/write/exec support).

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

If you prefer not to self-host a Worker, you can point compatible clients at an external managed relay such as `https://app.mmmux.com/mcp` and switch back to `diy_cloudflare` mode in extension options at any time.
