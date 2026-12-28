# Browser Extension

The `mmmux - Dual-Engine AI Connector` (`26.1228.2`) Chrome MV3 extension bridges WebChat surfaces (ChatGPT, Gemini, DeepSeek, Doubao) with your local runtime via Dual-Engine architecture (Engine 1 OAuth 2.1 MCP + Engine 2 DOM `[mmmux wake]` receipt injection).

## 1. Native Messaging Compatibility

The extension connects exclusively to native host `dev.mmmux.mmmuxd` over the local mode-0600 Unix-domain socket. Permission denials and mid-flight mutation disconnects always fail closed.

## 2. Modes & Safety

- **Self-Hosted Preset (`diy_cloudflare`)**: Switch the extension Options preset to `diy_cloudflare` and enter your own `https://your-worker.workers.dev/mcp` endpoint (`device_rank = 1`), or use the default `https://app.mmmux.com/mcp` managed preset.
- **Shared Composer Draft Safety (`Ext-DraftClearShared`)**: Tracks `composerEditRevision`, IME `isComposing` state, and revocable `data-h2w-clear-lease` + `data-h2w-self-write-op` cross-world leases so user-typed drafts are never lost on failed insertions (`SemiAutoDraft` default, idle-guarded `AutoSendWhenIdle` opt-in).
- **Control Center Sync**: Binds `workerInstanceId` with monotonic `(sessionEpoch, syncSeq)` ordering, subscribes to `/api/v2/events/stream`, and ignores stale or conflicting `entitlement_push_v2` frames.
