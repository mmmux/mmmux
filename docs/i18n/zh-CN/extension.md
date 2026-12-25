# 浏览器扩展

`mmmux - Dual-Engine AI Connector`（`2.0.0`）Chrome MV3 扩展用于在 WebChat 页面（ChatGPT、Gemini、DeepSeek、豆包等）与本地运行时之间建立双向控制。

## 1. Native Messaging 兼容策略

扩展仅通过本机 mode-0600 Unix 域套接字连接原生宿主 `dev.mmmux.mmmuxd`。权限拒绝或变更执行中途断连始终 fail-closed 失败关闭。

## 2. 连接模式与安全保障

- **自托管预设（`diy_cloudflare`）**：在扩展设置中选择 `diy_cloudflare` 预设并填入你自己的 `https://your-worker.workers.dev/mcp` 入口（`device_rank = 1`）。
- **输入草稿保护（`Ext-DraftClearShared`）**：持续追踪 `composerEditRevision`、输入法 `isComposing` 状态与可撤销的 `data-h2w-clear-lease` + `data-h2w-self-write-op` 跨世界租约，确保插入失败时绝不误删用户输入。
- **控制中心状态同步**：通过 `workerInstanceId` 与单调递增的 `(sessionEpoch, syncSeq)` 序保活同步，自动丢弃过期或冲突的 `entitlement_push_v2` 帧。
