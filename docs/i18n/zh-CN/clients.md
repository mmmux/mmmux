# 客户端与 ADE 接入

自由选择你喜欢的任意聊天工具、AI IDE 或 Agentic Development Environment（`ADE`）。`mmmux` 提供标准的 Streamable HTTP MCP（支持 OAuth 2.1）与本地回环 MCP，兼容生态中所有主流客户端。

## 1. 三类入口阶梯

黄金推荐范式以 **「云端主力 Agent（总控大脑） + `mmmux`（中间层与 Wake Router） + 本机 Coding Agent/算力（手脚）」** 为核心：

| 阶梯 | 入口形态 | 接入协议与通道 | 代表工具 |
| --- | --- | --- | --- |
| **Tier 1（最推荐主力）** | **云端自治 Agent 与 Bot** | Engine 1 OAuth 2.1 MCP + Webhook Wake + 桌面监工台 | `Gemini Agent`、`Claude / Claude Duet`、`ChatGPT Dots`、`Grokbot`、`Muse` |
| **Tier 2** | **普通回合制 Web Chat** | Engine 2 浏览器扩展（`SemiAutoDraft` / 空闲 `AutoSendWhenIdle`，不走套壳浏览器路线）+ 桌面监工台 | `ChatGPT`、`Claude`、`Gemini`、`DeepSeek`、`Grok`、`Perplexity`、`Notion AI` |
| **Tier 3** | **本地 IDE、ADE 与 CLI** | Pro（`?profile=pro`，`18` 工具）跨机 P2P / 中继 | `Cursor`、`Claude Code`、`Codex`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Zed`、`Cline` |
| **桌面聊天客户端** | **桌面多模型聊天应用** | 默认（`6` 工具）或 `?profile=pro` | `Claude Desktop`、`Cherry Studio`、`T3 Chat` |

## 2. 标准 MCP 连接（`Streamable HTTP` / 本地回环）

对于 AI IDE、ADE 与桌面聊天客户端（`Cursor`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`、`Cherry Studio`、`Claude Desktop`），只需在客户端的 `mcpServers` 配置中填入你的远程 `/mcp?profile=pro` 或本地回环地址：

```json
{
  "mcpServers": {
    "mmmux": {
      "url": "https://your-worker.workers.dev/mcp?profile=pro"
    }
  }
}
```

对于 Web AI 连接器（`ChatGPT`、`Claude`、`Gemini`、`Grok`、`Perplexity`、`Notion AI`）：

1. 打开对应 AI 平台的 MCP / Connector 设置页面。
2. 填入你的 `/mcp` 入口地址（`https://your-worker.workers.dev/mcp`）。
3. 完成 OAuth 授权并在本地终端确认配对验证码。

## 3. 黄金范式与 Token 价值最大化工作流

- **云端大脑 + 本机手脚**：在手机或网页端用 `Gemini Agent`、`Claude / Claude Duet`、`ChatGPT Dots`、`Grokbot` 或 `Muse` 统筹多机并行，本机 Coding Agent 执行并在完工/阻塞时通过 `[mmmux wake]` 自动唤醒主对话。
- **最大化订阅与本地算力价值**：云端包月订阅专注规划与裁决，选项/审批阻塞直接在桌面监工台原地解决，配合 `final_excerpt` 优先的紧凑 inbox 极大降低主对话上下文消耗。
- **不走套壳浏览器路线**：普通网页聊天（`ChatGPT`、`Claude`、`Gemini`、`DeepSeek`、`Grok`）留在原生浏览器标签页由 Engine 2 MV3 扩展桥接（默认 `SemiAutoDraft` 或严格空闲 `AutoSendWhenIdle`）；本地 IDE（`Cursor`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`）共享同一 `mmmuxd` 三级安全护栏与零重放去重平面。
