# 系统架构

*不是终端。超越终端，超越多路复用。*

`mmmux`（`MM MUX` — 多模型 × 多机器复用器）将品牌字典统一收敛在 [`brand.toml`](../../../brand.toml)，通过 `argv[0]` 将单个原生二进制分发到不同入口，并把 **N 类 AI 入口 × M 台异构机器与内核**收敛为一条零信任控制与监工窄腰。

## 1. 多入口分发

| 入口 | 角色 | 说明 |
| --- | --- | --- |
| `mm` | 主力 CLI | 极简日常命令（`mm status`、`mm ls`、`mm login`） |
| `mmmux` | 完整 CLI 别名 | 与 `mm` 完全等价 |
| `mmmuxd` | 后台守护进程 | 托管 `~/.config/mmmux/mmmuxd.sock`（`0600`）、WSS、P2P 与 `SessionGraph` |
| `mmmux.app` | 单一原生 `NSH` 应用（`com.mmmux.app`） | 双界面 `<Tray>`（常驻急停开关）+ `<Window id="main">`（M2 多内核工作台） |

跨平台服务标识符统一使用 `dev.mmmux.mmmuxd`（macOS LaunchAgent 与钥匙串）和 `mmmuxd.service`（Linux systemd 用户单元）。

## 2. 传输平面

- **本地回环**：工作站本机直连 IPC / HTTP MCP，零外部网络依赖。
- **无网卡用户态 P2P**：基于非特权 UDP 套接字（零 `utun` / 零 `WinTun`，无需 `sudo` 或 UAC），在配置对端路由时支持 `100.64.0.0/10` 探测。
- **出站 WSS 中继**：工作站主动出站连接你自托管的 Cloudflare Worker 或可选托管中继（`https://app.mmmux.com/mcp`），零公网入站端口。
- **Fail-Closed 交付**：各传输路径共享统一的五元组变更去重注册表（`PostSendUnknownFailClosed`），结果不确定时绝不盲目重放写操作。

## 3. 自适应工具档位

- **Consumer 8-Tool 档位**：`list_computers`、`browse_files`、`read_files`、`task_events`、`task_wait`、`write_file`、`run_command`（前台最多等待 `12s` 后转入后台句柄）、`dispatch_agent`（原生桥接 `hc`；未安装任何本地执行后端时返回 `backend_unavailable`）。
- **完整 21 工具集（默认 `/mcp`）**：面向编码客户端开放完整的确定性文件、Git、命令执行、一步复合快照 `mmmux_inspect`、任务事件（`task_events`、`task_wait`）与终端原语（`mmmux_*` / `herdr_*` 兼容别名），权限在会话内按套餐或 PAT 自动生效。

## 4. 四档多内核优先级矩阵（`SessionKernel` 与 `SessionGraph`）

`mmmux` 作为可选多内核窄腰提供内置全兜底——用户可安装任意外部复用器子集，也可零外部复用器运行。自动探测与默认拉起顺序为 **`hc` → `rex` → `tmux` → `mm-native`**：

| 优先级 | 内核 | 传输与发现 | 原生优势与中间件补齐能力 |
| --- | --- | --- | --- |
| **1** | `herdr-core`（`hc`） | 本地 Unix Socket（`HC_SOCKET` / 默认）+ JSON Schema RPC + 事件流 | 原生 Socket API、事件流、OSC 7501、父子谱系、布局树与持久化；`mmmux` 补齐跨网 Relay/P2P、PAT 隔离、`/supervisor` 审批卡与零明文审计 |
| **2** | `rex` | 本地 Server API Unix Socket（`rex api call`）+ `rex events` 流 + OSC 7501 | 持久化布局树与 OSC 7501；`mmmux` 补齐环境变量谱系（`MMMUX_PARENT_SESSION_ID`）、`SessionGraph` 拓扑边与统一护栏 |
| **3** | `tmux`（3.3+） | 常驻 `tmux -CC` Control Mode（`%output`、`%window-*`、`%session-*`） | 通用无头 Unix 窗格；`mmmux` 补齐双轨状态引擎（**OSC 7501 → TOML 屏幕规则 → `15000` ms 静默防抖**）与环境变量谱系 |
| **4** | `mm-native` | 内置 `mmmuxd` PTY/Exec 宿主（零外部依赖兜底） | M1：`mmmuxd` 进程内常驻（NSH 窗口或 CLI 退出不中断）；M2：独立常驻 `mmmux-pty-sidecar` |

- **统一 `SessionGraph` SQLite WAL Schema**：在 `SqliteEventLedger`（`0600`）中扩展 `session_nodes`、`session_edges`（`spawned_by` / `controlled_by` / `communicates_with`）与 `session_comms`。每次在任意内核拉起会话均在 `env_clear()` 之上仅注入 3 个非敏感变量：`MMMUX_SESSION_ID`、`MMMUX_PARENT_SESSION_ID`、`MMMUX_SOCKET`。
- **跨机拓扑融合**：显式区分 `direct_enrolled`（独立运行 `mmmuxd`，通过 `computer="<device>"` 寻址）与 `bridged_via_hc`（经本机 `hc` 桥接代理可达，通过 `target="<machine>/<pane>"` 寻址），并提供 `mm runtime adopt <machine>` 引导升级为 `direct_enrolled`。
- **内置编排 Skill（`assets/mmmux-skill/`）**：轻量化入口与服务端版本 `26.1228.22` 强绑定，固化 `worker_done` + 结构化 `ask`、`Settled / Ended / Destroyed` 终态语义、`final_excerpt` 优先与零空转轮询。
- **Harness / Loop / Graph 工程不变量**：契约与 DAG 状态外置落盘，有界修复闭环严格收敛为 `accepted | blocked | exhausted`（`LoopTerminalOutcome`），支持局部失效传播，并将验收绑定至精确的 `HEAD SHA`（`ArtifactVerificationReceipt`）。
- **三通道 Wake Router（`WakeEvent`）与 `mm wake-hook`**：通过三条通道主动推送 `[mmmux wake]` 回执消除轮询：(1) Engine 2 浏览器扩展 DOM 注入（默认 `SemiAutoDraft` + 严格空闲态 `AutoSendWhenIdle`），(2) 桌面 NSH 托盘 + `mmmuxd.sock`（`graph.subscribe` / `wake.publish` / `wake.ack`）+ 回环 SSE `/v2/events/stream` + `mm wake-hook` 本地主动回调（`blocked`/`done`，`<= 280B` 脱敏），(3) 云端 Hub 无头 HMAC-SHA256 Webhook（严格 SSRF、`event_id` 幂等与 Kill Switch Fail-Closed 拦截）。

## 5. 黄金推荐范式与三类入口阶梯

最推荐的生产架构为 **「云端主力 Agent（总控大脑） + `mmmux`（零信任控制、多内核窄腰与 Wake Router） + 本机 Coding Agent/算力（手脚）」**：

1. **Tier 1 — 云端自治 Agent 与 Bot（最推荐主力）**：`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` 搭配 Engine 1 OAuth 2.1 MCP + 签名 Webhook Wake + NSH 监工台，实现手机/网页随时统筹多机并行与自动唤醒闭环。
2. **Tier 2 — 普通回合制 Web Chat**：`ChatGPT`、`Grok`、`Gemini`、`Perplexity`、`Notion AI`、`DeepSeek`、`Doubao`（豆包）（另含 `Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot` 核验中）留在原生标签页，通过 Engine 2 Chrome MV3 `26.1228.22` 扩展（默认 `SemiAutoDraft` 半自动草稿 / 严格空闲态 `AutoSendWhenIdle` DOM 回执注入）+ NSH 监工台协同 —— 明确不走套壳浏览器路线。
3. **Tier 3 — 本地 IDE / ADE / CLI**：`Cursor`、`Mira`、`Codex`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline` 接入统一 21 工具 `/mcp` 目录与跨机 P2P / 出站中继平面。

- **最大化 Token 价值**：游标 `task_events` 配合一步复合快照 `mmmux_inspect`、`[mmmux wake]` 主动唤醒以及 NSH 工作台原地点击解阻塞，省去一半以上主对话步数与 Token 消耗。

## 6. 统一任务状态监测与三层事件底座

与三通道 Wake Router 无缝合一，`mmmux` 以三层事件底座彻底取代外部 AI 自拼 shell 轮询与无状态 Serverless 队列瓶颈：

### Layer 1 · 本地守护进程（`SessionKernel` + 状态跳变监测 + SQLite 账本）
- **统一内核与适配器接口**：在 `hc`、`rex`、`tmux` 与 `mm-native` 上统一实现 `dispatch(target, text)`、`poll_status(target)`、`read_tail(target, lines)` 及全生命周期 `SessionKernel` Trait。
- **状态跳变监测与防误报机制**：优先原生事件驱动，辅以本地 5–10s 轮询兜底，仅在真实状态跳变（`working -> done | blocked | failed | idle`）时产生事件，平时零上行流量；引入 `status_confidence (exact | inferred)`、`turn` / `dispatch_id` 绑定与 `tmux` 静默防抖（默认 `15000` ms，结合前台进程、提示符与会话文件 `mtime`）。
- **本地 SQLite 事件账本**：持久化 `event_id`（UUIDv7/ULID）、`device_id`、`local_seq`、`task_id`、`parent_session`、`channel`、`target`、`prev_status`、`status`、`status_confidence`、`summary`、`completed_at_ms`，支持 `at-least-once` 断线补传与幂等去重。

### Layer 2 · 云端长连接事件总线（`cloud_cursor` 与零明文安全边界）
- **常驻有状态长连接**：可选托管 WebSocket/gRPC 长连接仅使用 30–60s 协议层 `ping`/`pong` 保活、不触发应用层写库，规避无状态 DO 日配额上限与单实例排队延迟。
- **双序递增与断线续读**：按云端入库顺序分配租户级严格单调递增 `cloud_cursor`，配合 `UNIQUE(tenant_id, event_id)` 幂等去重与增量流持久化（如保留 7 天），支持多客户端断线续读永不漏单。
- **零明文与 Secret Redactor 边界**：默认仅存储结构化元数据（或 E2EE 载荷）；显式开启外部 AI 紧凑摘要档时，本地先经 **Secret Redactor** 脱敏并硬截断至 `<= 280` 字节再上行（云端内存/库强制 `content_retained: false`），完整终端历史按需本地拉取。

### Layer 3 · 四端同源消费
- **主动 Push 消费端**：Web UI、NSH 桌面端与 IM Bot 直接订阅云端 WebSocket/SSE 事件流（或本地 `/v2/events/stream` + `mm wake-hook`）实现毫秒级终态送达；普通 Web Chat 由 Engine 2 扩展做 `SemiAutoDraft` / 空闲 `AutoSendWhenIdle` DOM 注入；Bot 宿主接收 HMAC-SHA256 + SSRF 防护 Webhook。
- **无入站 Webhook 的外部 AI（如 Gemini）极简只读 MCP 工具**：
  1. `task_events(since_cursor, task_ids?, limit?)`：增量拉取未消费终态事件（配合 `>= 5` 分钟定时巡检兜底）。
  2. `task_wait(task_ids, timeout_ms<=60000)`：默认等待 `25–45s`，任一目标进入终态即提前返回；到期返回结构化 `still_running` 与最新 `cloud_cursor` 且不报错，彻底消灭外部 AI 自拼 shell 轮询。

## 7. M1 / M2 工程路线图

总架构师签收规范见 [`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md)。

- **M1a（契约与中性色令牌）**：`DESIGN.md` 升级至 `2.2.0-neutral`（浅色 `#f5f6f7` / `#eef0f2` / `#ffffff`，深色 `#0e1012` / `#14171a` / `#181b1f`，品牌绿严格收敛至主按钮与关键激活态；状态淡底 `<= 10%` 且仅限 `Badge` 内部）并落地 `scripts/sync-design-tokens.mjs`；在 `ControlFrameV2` 中新增 `SupervisorActionDispatchV2` 与 `SupervisorActionReceiptV2`。
- **M1b（内核与拓扑图核心）**：落地 `SessionKernel` Trait、`SessionGraph` SQLite 表（`session_nodes` / `session_edges` / `session_comms`）、`MMMUX_SESSION_ID` / `MMMUX_PARENT_SESSION_ID` / `MMMUX_SOCKET` 注入、`hc` Socket 与进程内 `mm-native` 适配器、回环 SSE `/v2/events/stream`、`mm wake-hook` 以及 `direct_enrolled` vs `bridged_via_hc` 拓扑分类。
- **M1c（真实 WSS 动作下发与 6 棵兜底 CLI 树）**：打通真实 `SupervisorActionDispatchV2`（自由文本 `Steer` 采用设备级 Noise/Relay 会话密钥封装，枚举动作校验 `instruction_sha256` 与 `kill_switch_epoch_hint`，Hub 入队即丢弃内存明文 `content_retained: false`）；落地 6 棵 `mm` 兜底命令树（`doctor`、`runtime`、`exec`、`command`、`skill`、会话编排）。
- **M2（`rex` / `tmux -CC` 与 NSH `<Window id="main">`）**：新增 `rex` Server API 与 `tmux -CC` 适配器及 TOML 屏幕规则；将 `mm-native` 演进为独立常驻 `mmmux-pty-sidecar`；交付 NSH `<Window id="main">` 多内核工作台、6 个标准基础组件（`Button`、`Switch`、`Card`、`Badge`、`ApprovalCard`、`SessionRow`）与 `<Canvas>` VT 脏矩形终端逃生舱。
