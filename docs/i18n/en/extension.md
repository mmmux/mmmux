# Browser Extension

The `mmmux - Dual-Engine AI Connector` (`2.0.0`) Chrome MV3 extension bridges WebChat surfaces (ChatGPT, Gemini, DeepSeek, Doubao) with your local runtime.

## 1. Native Messaging Compatibility

The extension connects exclusively to native host `dev.mmmux.mmmuxd` over the local mode-0600 Unix-domain socket. Permission denials and mid-flight mutation disconnects always fail closed.

## 2. Modes & Safety

- **Self-Hosted Preset (`diy_cloudflare`)**: Switch the extension Options preset to `diy_cloudflare` and enter your own `https://your-worker.workers.dev/mcp` endpoint (`device_rank = 1`).
- **Shared Composer Draft Safety (`Ext-DraftClearShared`)**: Tracks `composerEditRevision`, IME `isComposing` state, and revocable `data-h2w-clear-lease` + `data-h2w-self-write-op` cross-world leases so user-typed drafts are never lost on failed insertions.
- **Control Center Sync**: Binds `workerInstanceId` with monotonic `(sessionEpoch, syncSeq)` ordering and ignores stale or conflicting `entitlement_push_v2` frames.
