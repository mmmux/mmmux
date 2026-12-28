# 浏览器扩展

`mmmux - Dual-Engine AI Connector`（`26.1228.2`+）Chrome MV3 扩展通过双引擎架构（Engine 1 OAuth 2.1 MCP + Engine 2 DOM `[mmmux wake]` 回执注入）连接 ChatGPT、Claude、Gemini 与 Grok 及你的本机运行时与电脑。

## 1. Native Messaging 兼容

扩展仅通过本机 `0600` 权限的 Unix 域 Socket 连接 `dev.mmmux.mmmuxd` 原生宿主；权限拒绝或传输中断一律按 fail-closed 安全失败处理。若本机宿主未安装或归属其他渠道，控制中心会显示引导卡片，支持一键复制 `mm native-host install` 并重试连接。

## 2. 模式与安全特性

- **一等支持平台**：ChatGPT、Claude 与 Gemini 通过静态 `content_scripts` 开箱即用，无需实验性提示词注入开关；Grok 在浏览器授予 `grok.com` 访问权限后动态启用。已下线的无 MCP 提示词注入站点（`z.ai`、`deepseek`）在升级后自动注销并保持 fail-closed 拒绝。
- **Porcelain 双主题界面与四拱门标志**：控制中心、设置页与页内悬浮 HUD 统一对齐 Porcelain 浅色/深色设计系统，支持跟随系统与手动切换（`System` / `Light` / `Dark`）、琥珀色置顶等待输入分组及官方四拱门渐变标志，不使用装饰性毛玻璃效果。
- **自托管预设（`diy_cloudflare`）**：可在扩展设置中切换为 `diy_cloudflare` 并填入你自己的 `https://your-worker.workers.dev/mcp` 端点（`device_rank = 1`），或继续使用默认托管预设 `https://app.mmmux.com/mcp`。
- **草稿防误清机制（`Ext-DraftClearShared`）**：跟踪 `composerEditRevision`、输入法 `isComposing` 状态及可撤销的 `data-h2w-clear-lease` + `data-h2w-self-write-op` 跨世界租约，确保注入失败时不丢失用户正在输入的内容（默认半自动草稿，可选空闲自动发送或仅通知）。
- **控制中心同步**：绑定 `workerInstanceId` 并校验单调 `(sessionEpoch, syncSeq)` 序列，订阅 `/api/v2/events/stream`，自动丢弃过期或冲突的 `entitlement_push_v2` 帧。
