# 浏览器扩展

`mmmux - Dual-Engine AI Connector`（`26.1228.2`）Chrome MV3 扩展通过双引擎架构（Engine 1 OAuth 2.1 MCP + Engine 2 DOM `[mmmux wake]` 回执注入）连接网页端对话（ChatGPT、Gemini、DeepSeek、豆包）与本机运行时。

## 1. Native Messaging 兼容

扩展仅通过本机 `0600` 权限的 Unix 域 Socket 连接 `dev.mmmux.mmmuxd` 原生宿主；权限拒绝或传输中断一律按 fail-closed 安全失败处理。

## 2. 模式与安全特性

- **自托管预设（`diy_cloudflare`）**：可在扩展设置中切换为 `diy_cloudflare` 并填入你自己的 `https://your-worker.workers.dev/mcp` 端点（`device_rank = 1`），或继续使用默认托管预设 `https://app.mmmux.com/mcp`。
- **草稿防误清机制（`Ext-DraftClearShared`）**：跟踪 `composerEditRevision`、输入法 `isComposing` 状态及可撤销的 `data-h2w-clear-lease` + `data-h2w-self-write-op` 跨世界租约，确保注入失败时不丢失用户正在输入的内容（默认 `SemiAutoDraft`，空闲时可选 `AutoSendWhenIdle`）。
- **控制中心同步**：绑定 `workerInstanceId` 并校验单调 `(sessionEpoch, syncSeq)` 序列，订阅 `/api/v2/events/stream`，自动丢弃过期或冲突的 `entitlement_push_v2` 帧。
