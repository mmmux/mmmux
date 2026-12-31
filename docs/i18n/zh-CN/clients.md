# 客户端与 ADE 接入

自由选择你喜欢的任意聊天工具、AI IDE 或 Agentic Development Environment（`ADE`）。`mmmux` 提供标准的 Streamable HTTP MCP（支持 OAuth 2.1）与本地回环 MCP，通过一条零信任窄腰让你已有的每一个 AI 安全连上你的每一台电脑。

## 1. 三类入口阶梯

黄金推荐范式以 **「云端主力 Agent（总控大脑） + `mmmux`（零信任控制、多内核中间层与 Wake Router） + 本机 Coding Agent/算力（手脚）」** 为核心：

| 阶梯 | 入口形态 | 接入协议与通道 | 代表工具 |
| --- | --- | --- | --- |
| **Tier 1（个人 Bot · 长期托管）** | **云端自治 Agent 与 Bot** | Engine 1 OAuth 2.1 MCP + Webhook Wake + NSH 监工台 | `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`（规划中 / 逐项核验中） |
| **Tier 2（对话 Chat）** | **原生 MCP / 浏览器扩展桥接** | 原生 OAuth MCP 或 Engine 2 Chrome MV3 `26.1228.22` 扩展（`SemiAutoDraft` / 空闲 `AutoSendWhenIdle`，不走套壳浏览器路线）+ NSH 监工台 | 原生直连：`ChatGPT`、`Grok`、`Perplexity`、`Notion AI`、`Gemini Enterprise`；扩展桥接：`ChatGPT 网页版`、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包）；MCP 连接器核验中：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot` |
| **Tier 3（开发 ADE / IDE）** | **本地 IDE、ADE 与 CLI** | 统一 `/mcp`（`21` 工具）跨机 P2P / 中继 | `Cursor`（已验证）；`Mira`、`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Zed`、`Cline`（逐项核验中） |
| **桌面聊天客户端** | **桌面多模型聊天应用** | 统一 `/mcp`（默认 `21` 工具，可选 `?profile=consumer`） | `ChatGPT Desktop`、`Cherry Studio`、`T3 Chat` |

## 2. 标准 MCP 连接（`Streamable HTTP` / 本地回环）

### 支持状态与计划/地区限制（分开标注，不夸大）

- **原生直连（OAuth / 远程 MCP，已验证）**：`ChatGPT`（Pro/Business/Enterprise/Desktop，自定义 MCP 与写操作受计划与工作区权限限制）、`Grok`（受订阅计划与地区限制）、`Perplexity`（受计划与端侧入口限制）、`Notion AI`（受工作区套餐与管理员策略限制）、`Gemini Enterprise`（受组织计划与地区限制）、`Cursor`。
- **浏览器扩展桥接（免高阶计划，已验证）**：`ChatGPT 网页版`（含 Free/Plus）、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包）。
- **支持 MCP Connector · 规划中 / 逐项核验中（未标为已支持）**：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`（均受对应平台套餐、管理员权限与地区开放范围限制），以及个人 Bot / 开发 ADE（`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`、`Mira`、`Antigravity`、`Codex`、`Orca`、`Cline`）。

对于 AI IDE、ADE 与桌面聊天客户端（`Cursor`、`Mira`、`ChatGPT Desktop`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`、`Cherry Studio`），只需在客户端的 `mcpServers` 配置中填入你的统一远程 `/mcp` 或本地回环地址：

```json
{
  "mcpServers": {
    "mmmux": {
      "url": "https://your-worker.workers.dev/mcp"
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
- **最大化订阅与本地算力价值**：游标 `task_events` 配合一步复合快照 `mmmux_inspect`，将选项/审批阻塞交由 NSH 监工台原地处理，并通过 `final_excerpt` 优先的紧凑摘要省下超过一半的主对话步数与 Token。
- **不走套壳浏览器路线**：普通网页聊天（`ChatGPT 网页版`、`Gemini 网页版`、`DeepSeek`、`Doubao`（豆包））留在原生浏览器标签页由 Engine 2 MV3 `26.1228.22` 扩展桥接（默认 `SemiAutoDraft` 或严格空闲 `AutoSendWhenIdle`）；本地 IDE（`Cursor`、`Mira`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`）共享同一 `mmmuxd` 三级安全护栏与零重放去重平面。

## 4. 从对话打开子任务现场

以 Mira、Orca 等客户端为例，先将可配置的子任务交给 mmmux，通过 hc 启动。仅在客户端内部执行的子代理需要客户端提供接入点。

设计示例：同时派出测试和审查任务。展开主任务，选择测试终端查看失败命令，再打开审查会话查看待确认的问题。关闭查看窗口后，工作进程继续运行。已结束任务能查看的内容取决于终端保留的历史。

### `mmmux` 带来的六项明确增量

1. **按主任务整理**：通过 `SessionGraph` 记录已知的父子关系。其他获授权的入口可以沿着这些关系找到同一子任务。
2. **多机细粒度权限隔离**：通过细粒度 PAT 限定每个调用方可触达的设备、目录与 MCP 工具范围，配合 `openat(O_DIRECTORY | O_NOFOLLOW)`、`env_clear()` 与单调 `(daemon_instance_id, kill_switch_epoch)` Kill Switch。
3. **异构无 `hc` 机器统一纳管**：装有 `rex`、`tmux` 或零外部复用器（`mm-native`）的机器会与 `hc` 节点一起进入同一雷达，共享一致的 `mmmux_inspect`、`mm ls`、`mm send`、`mm wait` 工作流。
4. **本地回调**：通过 `mm wake-hook` 将阻塞或完成事件投递到本地命令或回环 Webhook。客户端负责关联原话题。
5. **跨机拓扑融合（`direct_enrolled` vs `bridged_via_hc`）**：`mmmux_inspect`、`SessionGraph` 与 NSH 显式标注远端节点模式：
   - `direct_enrolled`：目标机运行独立注册的 `mmmuxd`（`computer="<device>"`），具备完整沙箱、PAT 与 Kill Switch 强制边界。
   - `bridged_via_hc`：通过本机 `hc` 桥接可达的远端主机（`target="<machine>/<pane>"`）。执行 `mm runtime adopt <machine>` 即可一键引导升级为 `direct_enrolled`，消除双网络割裂。
6. **NSH `Needs input` 全局监工增量**：`<Tray>` 常驻提供急停开关与角标计数，`<Window id="main">`（M2）将跨所有机器与内核（`hc` / `rex` / `tmux` / `mm-native`）的 `Needs input` 卡片统一置顶在 `Working` 与 `Done` 之上，并附带内置 VT 逃生舱与一键外置终端接管。

完整 M1/M2 设计规范见 [`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md)。
