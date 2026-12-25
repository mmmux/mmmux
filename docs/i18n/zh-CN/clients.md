# 客户端与 ADE 接入

自由选择你喜欢的任意聊天工具、AI IDE 或 Agentic Development Environment（`ADE`）。`mmmux` 提供标准的 Streamable HTTP MCP（支持 OAuth 2.1）与本地回环 MCP，兼容生态中所有主流客户端。

## 1. 三类入口阶梯

黄金推荐范式以 **「云端主力 Agent（总控大脑） + `mmmux`（中间层与 Wake Router） + 本机 Coding Agent/算力（手脚）」** 为核心：

| 阶梯 | 入口形态 | 接入协议与通道 | 代表工具 |
| --- | --- | --- | --- |
| **Tier 1（个人 Bot · 长期托管）** | **云端自治 Agent 与 Bot** | Engine 1 OAuth 2.1 MCP + Webhook Wake + 桌面监工台 | `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`（规划中 / 逐项核验中） |
| **Tier 2（对话 Chat）** | **原生 MCP / 浏览器扩展桥接** | 原生 OAuth MCP 或 Engine 2 浏览器扩展（`SemiAutoDraft` / 空闲 `AutoSendWhenIdle`，不走套壳浏览器路线）+ 桌面监工台 | 原生直连：`ChatGPT`、`Grok`、`Perplexity`、`Notion AI`、`Gemini Enterprise`；扩展桥接：`ChatGPT 网页版`、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包）；MCP 连接器核验中：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot` |
| **Tier 3（开发 ADE / IDE）** | **本地 IDE、ADE 与 CLI** | Pro（`?profile=pro`，`18` 工具）跨机 P2P / 中继 | `Cursor`（已验证）；`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Zed`、`Cline`（逐项核验中） |
| **桌面聊天客户端** | **桌面多模型聊天应用** | 默认（`6` 工具）或 `?profile=pro` | `ChatGPT Desktop`、`Cherry Studio`、`T3 Chat` |

## 2. 标准 MCP 连接（`Streamable HTTP` / 本地回环）

### 支持状态与计划/地区限制（分开标注，不夸大）

- **原生直连（OAuth / 远程 MCP，已验证）**：`ChatGPT`（Pro/Business/Enterprise/Desktop，自定义 MCP 与写操作受计划与工作区权限限制）、`Grok`（受订阅计划与地区限制）、`Perplexity`（受计划与端侧入口限制）、`Notion AI`（受工作区套餐与管理员策略限制）、`Gemini Enterprise`（受组织计划与地区限制）、`Cursor`。
- **浏览器扩展桥接（免高阶计划，已验证）**：`ChatGPT 网页版`（含 Free/Plus）、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包）。
- **支持 MCP Connector · 规划中 / 逐项核验中（未标为已支持）**：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`（均受对应平台套餐、管理员权限与地区开放范围限制），以及个人 Bot / 开发 ADE（`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`、`Antigravity`、`Codex`）。

对于 AI IDE、ADE 与桌面聊天客户端（`Cursor`、`ChatGPT Desktop`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`、`Cherry Studio`），只需在客户端的 `mcpServers` 配置中填入你的远程 `/mcp?profile=pro` 或本地回环地址：

```json
{
  "mcpServers": {
    "mmmux": {
      "url": "https://your-worker.workers.dev/mcp?profile=pro"
    }
  }
}
```

对于支持远程 MCP Connector 的 Web AI 客户端（已验证：`ChatGPT`、`Grok`、`Perplexity`、`Notion AI`、`Gemini Enterprise`；核验中：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`）：

1. 打开对应 AI 平台的 MCP / Connector 设置页面。
2. 填入你的 `/mcp` 入口地址（`https://your-worker.workers.dev/mcp`）。
3. 完成 OAuth 授权并在本地终端确认配对验证码。

## 3. 黄金范式与 Token 价值最大化工作流

- **云端大脑 + 本机手脚**：在手机或网页端用 `Muse`、`GrokBot`、`ChatGPT Dot` 或 `Gemini Agent` 统筹多机并行，本机 Coding Agent 执行并在完工/阻塞时通过 `[mmmux wake]` 自动唤醒主对话。
- **最大化订阅与本地算力价值**：云端包月订阅专注规划与裁决，选项/审批阻塞直接在桌面监工台原地解决，配合 `final_excerpt` 优先的紧凑 inbox 极大降低主对话上下文消耗。
- **不走套壳浏览器路线**：普通网页聊天（`ChatGPT 网页版`、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包））留在原生浏览器标签页由 Engine 2 MV3 扩展桥接（默认 `SemiAutoDraft` 或严格空闲 `AutoSendWhenIdle`）；本地 IDE（`Cursor`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`）共享同一 `mmmuxd` 三级安全护栏与零重放去重平面。
