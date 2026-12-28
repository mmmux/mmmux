# Browser Extension

The `mmmux - Dual-Engine AI Connector` (`26.1228.2`+) Chrome MV3 extension bridges ChatGPT, Claude, Gemini, and Grok with your local runtime and computers via Dual-Engine architecture (Engine 1 OAuth 2.1 MCP + Engine 2 DOM `[mmmux wake]` receipt injection).

## 1. Native Messaging Compatibility

The extension connects exclusively to native host `dev.mmmux.mmmuxd` over the local mode-0600 Unix-domain socket. Permission denials and mid-flight mutation disconnects always fail closed. If the native host is missing or owned by another channel, Control Center shows an onboarding card with one-click copy for `mm native-host install` and a retry button.

## 2. Modes & Safety

- **First-Class Supported Surfaces**: ChatGPT, Claude, and Gemini run out of the box via static `content_scripts` without experimental prompt-injection toggles. Grok runs dynamically when Chrome grants site access to `grok.com`. Retired non-MCP prompt-injection sites (`z.ai`, `deepseek`) are removed and fail closed on upgrade.
- **Porcelain Dual-Theme UI & 4-Arch Brand Mark**: Control Center, Options, and the in-page floating HUD follow the Porcelain Light and Dark design system with system auto-follow plus a manual theme selector (`System` / `Light` / `Dark`), amber-pinned `Needs input` grouping, and the official 4-arch gradient mark without decorative glassmorphism.
- **Self-Hosted Preset (`diy_cloudflare`)**: Switch the extension Options preset to `diy_cloudflare` and enter your own `https://your-worker.workers.dev/mcp` endpoint (`device_rank = 1`), or use the default `https://app.mmmux.com/mcp` managed preset.
- **Shared Composer Draft Safety (`Ext-DraftClearShared`)**: Tracks `composerEditRevision`, IME `isComposing` state, and revocable `data-h2w-clear-lease` + `data-h2w-self-write-op` cross-world leases so user-typed drafts are never lost on failed insertions (`Draft in input (Safe)` default, idle-guarded `Auto-send when idle`, or `Notify only`).
- **Control Center Sync**: Binds `workerInstanceId` with monotonic `(sessionEpoch, syncSeq)` ordering, subscribes to `/api/v2/events/stream`, and ignores stale or conflicting `entitlement_push_v2` frames.
