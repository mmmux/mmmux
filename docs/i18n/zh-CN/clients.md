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

## 4. 与 Mira / Orca / Cursor 等本地重客户端的组合范式

如果你长期只在单台工作站上使用 `hc`（`herdr-core`）搭配 `Mira`、`Orca` 或 `Cursor` 等重客户端，**单机场景并不一定需要 `mmmux`**。下表诚实对比单机 `Mira + hc` 与 `Mira + mmmux + hc` 的边界与增量价值：

| 对比维度 | 单机 `Mira + hc` | `Mira + mmmux + hc` |
| --- | --- | --- |
| **单机终端速度** | 本机 IPC 直连、链路最短——只守着一台机器和一个客户端时已足够 | 增加薄层零信任控制面，保留本机直连速度与 `hc` 无损接管 |
| **跨 AI 产品接力** | 绑定在 `Mira` 自身会话与本地视图内 | 共享 `SessionGraph`：早手机 Bot 派单 → 午网页 Gemini 审代码 → 晚 `Mira` / `Cursor` / NSH 工作台接管 |
| **多机细粒度权限隔离** | 往往需要宽泛宿主信任或逐台配置 SSH | 默认只读、细粒度 PAT 目录/工具/设备隔离、`20s → 300s` 审批卡与一键 Kill Switch |
| **异构无 `hc` 机器纳管** | 依赖每台目标机安装 `hc` | 统一优先级平面（`hc → rex → tmux → mm-native`）：无缝纳管 `tmux` VPS 与零复用器裸机 |
| **本地 Bot 主动回传** | 需要自写轮询或胶水脚本 | 内置 `mm wake-hook`，在 `blocked` / `done` 跳变时触发本地命令或回环 Webhook（`<= 280B` 脱敏） |
| **跨机拓扑与全局监工** | 多机视图分散或仅靠桥接窗格拼装 | 明确区分 `direct_enrolled` 与 `bridged_via_hc`（`mm runtime adopt <machine>`），在 NSH `<Window id="main">` 跨机置顶 `Needs input` 雷达 |

### `mmmux` 带来的六项明确增量

1. **跨 AI 产品接力**：换大脑不丢手脚。每次经由任意内核拉起会话都会注入 `MMMUX_SESSION_ID`、`MMMUX_PARENT_SESSION_ID` 与 `MMMUX_SOCKET`，在 `SessionGraph` 中自动沉淀跨入口谱系（无论发起方是手机 Bot、网页 Chat 还是 `Mira` / `Orca` / `Cursor`）。
2. **多机细粒度权限隔离**：通过细粒度 PAT 限定每个调用方可触达的设备、目录与 MCP 工具范围，配合 `openat(O_DIRECTORY | O_NOFOLLOW)`、`env_clear()` 与单调 `(daemon_instance_id, kill_switch_epoch)` Kill Switch。
3. **异构无 `hc` 机器统一纳管**：装有 `rex`、`tmux` 或零外部复用器（`mm-native`）的机器会与 `hc` 节点一起进入同一雷达，共享一致的 `mmmux_inspect`、`mm ls`、`mm send`、`mm wait` 工作流。
4. **`mm wake-hook` 主动回传**：构建在 `mmmuxd.sock` `graph.subscribe` 与本地回环 SSE（`/v2/events/stream`，支持 `Last-Event-ID` 无损续传）之上；一旦会话跳变至 `blocked` 或 `done`，按 `(event_id, hook_id)` 去重并以 `<= 280B` 脱敏载荷回调本地命令或回环 Webhook，自动唤醒 `Mira` / `OrcaBot` 而无需空转轮询。
5. **跨机拓扑融合（`direct_enrolled` vs `bridged_via_hc`）**：`mmmux_inspect`、`SessionGraph` 与 NSH 显式标注远端节点模式：
   - `direct_enrolled`：目标机运行独立注册的 `mmmuxd`（`computer="<device>"`），具备完整沙箱、PAT 与 Kill Switch 强制边界。
   - `bridged_via_hc`：通过本机 `hc` 桥接可达的远端主机（`target="<machine>/<pane>"`）。执行 `mm runtime adopt <machine>` 即可一键引导升级为 `direct_enrolled`，消除双网络割裂。
6. **NSH `Needs input` 全局监工增量**：`<Tray>` 常驻提供急停开关与角标计数，`<Window id="main">`（M2）将跨所有机器与内核（`hc` / `rex` / `tmux` / `mm-native`）的 `Needs input` 卡片统一置顶在 `Working` 与 `Done` 之上，并附带内置 VT 逃生舱与一键外置终端接管。

完整 M1/M2 设计规范见 [`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md)。
