# 系统架构

*不是终端。超越终端，超越多路复用。*

`mmmux`（`MM MUX` — 多模型 × 多机器复用器）将品牌字典统一收敛在 [`brand.toml`](../../../brand.toml)，并通过 `argv[0]` 将单个原生二进制分发到不同入口。

## 1. 多入口分发

| 入口 | 角色 | 说明 |
| --- | --- | --- |
| `mm` | 主力 CLI | 极简日常命令（`mm status`、`mm ls`、`mm login`） |
| `mmmux` | 完整 CLI 别名 | 与 `mm` 完全等价 |
| `mmmuxd` | 后台守护进程 | 托管 `~/.config/mmmux/mmmuxd.sock`（`0600`）、WSS 与 P2P |
| `mmmux.app` | 原生 `NSH` 托盘（`com.mmmux.app`） | 连接 `mmmuxd.sock` 并提供即时急停开关 |
| `mmmux` / `hm` | `1.x` 兼容入口 | 输出单行弃用提示并平滑转发 |

跨平台服务标识符统一使用 `dev.mmmux.mmmuxd`（macOS LaunchAgent 与钥匙串）和 `mmmuxd.service`（Linux systemd 用户单元）。

## 2. 传输平面

- **本地回环**：工作站本机直连 IPC / HTTP MCP，零外部网络依赖。
- **无网卡用户态 P2P**：基于非特权 UDP 套接字（零 `utun` / 零 `WinTun`，无需 `sudo` 或 UAC），在配置对端路由时支持 `100.64.0.0/10` 探测。
- **出站 WSS 中继**：工作站主动出站连接你自托管的 Cloudflare Worker 或可选托管中继（`https://app.mmmux.com/mcp`），零公网入站端口。
- **Fail-Closed 交付**：四条传输路径共享统一的五元组变更去重注册表（`PostSendUnknownFailClosed`），结果不确定时绝不盲目重放写操作。

## 3. 自适应工具档位

- **Consumer 8-Tool 档位**：`list_computers`、`browse_files`、`read_files`、`task_events`、`task_wait`、`write_file`、`run_command`（前台最多等待 `12s` 后转入后台句柄）、`dispatch_agent`（原生桥接 `hc`；未安装任何本地执行后端时返回 `backend_unavailable`）。
- **完整 20 工具集（默认 `/mcp`）**：面向编码客户端开放完整的确定性文件、Git、命令执行、任务事件（`task_events`、`task_wait`）与终端原语（`mmmux_*` / `herdr_*` 兼容别名），权限在会话内按套餐或 PAT 自动生效。

## 4. 统一编排中间层与后端能力矩阵

`mmmux` 作为上层任意入口（Web Chat、IDE/ADE、Bot、Webhook）与底层终端协调器（`hc` / `rex` / `tmux`）之间的统一中间层，将执行面收敛为 `Run / Task / Dispatch / Decision Gate / SessionStream`（见 `crates/mmmux-proto/src/orchestration.rs`）：

| 后端适配器 | 原生优势 | `mmmux` 中间层补齐能力 |
| --- | --- | --- |
| `hc`（Herdr Core） | 结构化窗格 IPC、`<hc from="...">` 路由、原生多标签页 | 跨网加密 Relay/P2P、`/supervisor` 结构化审批卡、Auto-Continue、零明文审计 |
| `rex` | 持久化会话树与高速本地 PTY 多路复用 | 统一 `SessionStream`、`/runtimes` 无损接管、急停开关与三层护栏 |
| `tmux` | 通用无头 Unix 窗格与 attach/capture 生态 | 剥离 ANSI 的结构化事件流、后续队列指令、远程 MCP 调度 |
| `direct_model_future` | 未来 BYOK / 订阅额度直连模型流 | 零改造复用同一套 `SessionStream` 与 Decision Gate 交互组件 |

- **内置编排 Skill（`assets/mmmux-skill/`）**：主入口严格控制在 `<= 150` 行与 `< 12 KiB` 并与服务端版本 `26.1228.2` 强绑定，固化 `worker_done` + 结构化 `ask`、`Settled / Ended / Destroyed` 终态语义、`final_excerpt` 优先与派完即停不空转等 Token 价值最大化准则。
- **Harness / Loop / Graph 工程不变量**：契约与 DAG 状态外置落盘，有界修复闭环严格收敛为 `accepted | blocked | exhausted`（`LoopTerminalOutcome`），支持局部失效传播，并将每次 `accepted` 验收强绑定到精确的 `HEAD SHA`（`ArtifactVerificationReceipt`）。
- **三通道 Wake Router（`WakeEvent`）**：通过三条基础通道主动推送 `[mmmux wake]` 完工/阻塞回执以消除主对话空转轮询：(1) Engine 2 浏览器扩展 DOM 注入（默认 `SemiAutoDraft` + 严格空闲态才触发的 `AutoSendWhenIdle`），(2) 桌面 NSH 托盘 + `mmmuxd.sock`（`wake.publish`/`wake.list`/`wake.ack`），(3) 云端 Hub 无头 HMAC-SHA256 Webhook（严格 SSRF 防护、`event_id` 幂等去重与 Kill Switch Fail-Closed 拦截）。

## 5. 黄金推荐范式与三类入口阶梯

最推荐的生产架构为 **「云端主力 Agent（总控大脑） + `mmmux`（安全中间层、多机编排与 Wake Router） + 本机 Coding Agent/算力（手脚）」**：

1. **Tier 1 — 云端自治 Agent 与 Bot（最推荐主力）**：`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` 搭配 Engine 1 OAuth 2.1 MCP + 签名 Webhook Wake + 桌面监工台，实现手机/网页随时统筹多机并行与自动唤醒闭环。
2. **Tier 2 — 普通回合制 Web Chat**：`ChatGPT`、`Grok`、`Gemini`、`Perplexity`、`Notion AI`、`DeepSeek`、`Doubao`（豆包）（另含 `Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot` 核验中） 留在原生标签页，通过 Engine 2 浏览器扩展（默认 `SemiAutoDraft` 半自动草稿 / 严格空闲态 `AutoSendWhenIdle` DOM 回执注入）+ 桌面监工台协同 —— 明确不走套壳浏览器路线。
3. **Tier 3 — 本地 IDE / ADE / CLI**：`Cursor`、`Codex`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB` 接入 Pro 20-Tool 跨机 P2P / 出站中继平面。

- **最大化 Token 价值**：已有的云端包月订阅专注规划拆单与裁决，本地 Coding Agent 与本地模型负责多线执行与交叉审计；配合紧凑 inbox、`[mmmux wake]` 主动唤醒以及监工台原地点击解阻塞，极大压缩主对话上下文消耗。

## 6. 统一任务状态监测与三层事件底座

与三通道 Wake Router 无缝合一，`mmmux` 以三层事件底座彻底取代外部 AI 自拼 shell 轮询与无状态 Serverless 队列瓶颈：

### Layer 1 · 本地守护进程（`Channel Adapter` + 状态跳变监测 + SQLite 账本）
- **统一 `Channel Adapter` 接口**：在 `herdr`（原生 socket）、`hc`（CLI/API）、`rex` 与 `tmux` 上统一实现 `dispatch(target, text)`、`poll_status(target)` 与 `read_tail(target, lines)`。
- **状态跳变监测与防误报机制**：优先原生事件驱动，辅以本地 5–10s 轮询兜底，仅在真实状态跳变（`working -> done | blocked | failed | idle`）时产生事件，平时零上行流量；引入 `status_confidence (exact | inferred)`、`turn` / `dispatch_id` 绑定与 `tmux` 静默防抖（结合前台进程、提示符与会话文件 `mtime`），杜绝误报与旧轮次重复结单。
- **本地 SQLite 事件账本**：持久化 `event_id`（UUIDv7/ULID）、`device_id`、`local_seq`、`task_id`、`parent_session`、`channel`、`target`、`prev_status`、`status`、`status_confidence`、`summary`、`completed_at_ms`，支持 `at-least-once` 断线补传与幂等去重。

### Layer 2 · 云端长连接事件总线（`cloud_cursor` 与零明文安全边界）
- **常驻有状态长连接**：可选托管 WebSocket/gRPC 长连接仅使用 30–60s 协议层 `ping`/`pong` 保活、不触发应用层写库，规避无状态 DO 日配额上限与单实例排队延迟。
- **双序递增与断线续读**：按云端入库顺序分配租户级严格单调递增 `cloud_cursor`，配合 `UNIQUE(tenant_id, event_id)` 幂等去重与增量流持久化（如保留 7 天），支持多客户端断线续读永不漏单。
- **零明文与 Secret Redactor 边界**：默认仅存储结构化元数据（或 E2EE 载荷）；显式开启外部 AI 紧凑摘要档时，本地先经 **Secret Redactor** 脱敏并硬截断至 `<= 280` 字节再上行，完整终端历史按需本地拉取。

### Layer 3 · 四端同源消费
- **主动 Push 消费端**：Web UI、桌面 App 与飞书/Telegram 等直接订阅云端 WebSocket/SSE 事件流实现毫秒级终态送达；普通 Web Chat 由 Engine 2 扩展做 `SemiAutoDraft` / 空闲 `AutoSendWhenIdle` DOM 注入；Bot 宿主接收 HMAC-SHA256 + SSRF 防护 Webhook。
- **无入站 Webhook 的外部 AI（如 Gemini）极简只读 MCP 工具**：
  1. `task_events(since_cursor, task_ids?, limit?)`：增量拉取未消费终态事件（配合 `>= 5` 分钟定时巡检兜底）。
  2. `task_wait(task_ids, timeout_ms<=60000)`：默认等待 `25–45s`，任一目标进入终态即提前返回；到期返回结构化 `still_running` 与最新 `cloud_cursor` 且不报错，彻底消灭外部 AI 自拼 shell 轮询。
