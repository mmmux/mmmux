# mmmux

<p align="center">
  <strong>MM MUX</strong> — <em>不是终端。超越终端，超越多路复用。</em>
</p>

<p align="center">
  <a href="https://mmmux.com">mmmux.com</a> · <a href="#30-秒快速开始">快速开始</a> · <a href="docs/i18n/zh-CN/quick-start.md">完整文档</a> · <a href="https://app.mmmux.com">云端控制台</a> · <a href="https://github.com/mmmux/mmmux/releases">发布记录</a>
</p>

<p align="center">
  <a href="README.md">English</a> · 简体中文
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-666666?labelColor=333333" alt="MIT license" /></a>
</p>

---

**把你已在用的个人 Bot、对话 Chat 和开发 ADE，安全接到你自己的每一台电脑与服务器上。**

不用换掉正在付费的 AI 订阅，也不用装套壳浏览器 —— **默认只读保护、写前结构化审批、完工主动唤醒、跨入口历史消息接力**，MIT 开源、支持 Cloudflare 免费自托管、全程零公网入站端口。

## 三类日常入口并行协作（不是三选一）

同一个人一天里可以三类入口无缝接力：早上用**个人 Bot** 巡检派单，白天在**对话 Chat** 原生网页里审稿查表，晚上回**开发 ADE** 改代码发版 —— 机器不搬家，安全护栏与任务上下文始终同源：

| 入口阶梯 | 代表入口 | 适合谁 | 核心工作流 |
| --- | --- | --- | --- |
| **Tier 1 · 个人 Bot**<br>*(长期陪跑，整段托管)* | `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` | 独立开发者、管理者、多机玩家——希望把整段目标托管出去并在手机/网页随时验收的人 | 跨机器派发研发或巡检任务，完工或遇阻通过签名 Webhook 主动推送 `[mmmux wake]` 回执；配合审批卡与全局 Kill Switch 放心放权 |
| **Tier 2 · 对话 Chat**<br>*(零新 App，原生标签页)* | `ChatGPT`、`Grok`、`Gemini`、`Perplexity`、`Notion AI`、`DeepSeek`、`豆包` | 写作者、运营、研究者、日常订阅用户——直接复用现成聊天窗口，**绝不走套壳浏览器路线** | 原生 OAuth MCP 直连或由 Chrome MV3 扩展桥接（默认 `SemiAutoDraft` 半自动草稿 / 严格空闲 `AutoSendWhenIdle`）；先免费只读体验，需改文件时会话内热解锁 |
| **Tier 3 · 开发 ADE**<br>*(编码主场，跨机指挥)* | `Cursor`、`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline` | 多机并行与多分支协作的工程师——保留熟悉的编辑器 diff 与 worktree 体验 | 接入统一 `/mcp` 端点的完整 20 工具集，无损透传自有 Skill 与外部 MCP；本机改代码的同时驱动远端构建机编译、查 VPS 日志并在 `hc`/`rex`/`tmux` 保活长任务 |

> **历史消息接力与状态分组**：`mmmux` 支持已接入入口间的任务历史消息接力与多 Chat 并行，所有设备与窗格统一按 **`Needs input`（待处理置顶） / `Working` / `Done`** 分组呈现。接力范围严格以实际已接入并通过实测的入口为准，不夸大为全平台聊天记录自动无损同步。

## 分层架构：与 `herdr (hc)` / `rex` / `tmux` 上下层互补

`mmmux` **不替代**你的终端复用器，也**不替代**你的 IDE/ADE，而是作为中间控制面补齐跨入口授权、跨网路由、结构化审批与主动唤醒：

```text
  你已在用的三类 AI 入口                    安全调度、审批与事件控制面                   你的所有机器

  +-------------------------------+
  | Tier 1 · 个人 Bot             |---┐
  |   Muse / GrokBot /            |   |      +-----------------------------------+       +----------------------+
  |   ChatGPT Dot / Gemini Agent  |   |      |               mmmux               |       | 主力开发机           |
  +-------------------------------+   |      | OAuth 2.1 / 本地回环 / P2P / WSS  |------>|  (macOS / Linux)     |
  | Tier 2 · 对话 Chat            |---+----->| 三级护栏 · 20s->300s 审批续跑票据 |       +----------------------+
  |   ChatGPT / Grok / Gemini /   |   |      | 三层事件底座 · [mmmux wake] 唤醒  |       | 办公笔记本 / PC      |
  |   Perplexity / DeepSeek / 豆包|<--+------| 全局一键全断 Kill Switch          |<------|  (macOS / Windows)   |
  +-------------------------------+   |      +-----------------+-----------------+       +----------------------+
  | Tier 3 · 开发 ADE             |---┘                        |                         | 构建机 / 云端 VPS    |
  |   Cursor / Antigravity /      |                            v                         |  (编译 / 部署节点)   |
  |   Codex / Cline / Orca        |          +-----------------------------------+       +----------------------+
  +-------------------------------+          |        hc (Herdr) / rex / tmux    |
                                             | 本地执行底座（上下层配合，不替代）|
                                             | 会话保活 · 状态跳变采样 · 真终端舱|
                                             +-----------------------------------+
```

| 工具层 | 核心职责 | 交互界面 | 与 `mmmux` 的边界关系 |
| --- | --- | --- | --- |
| `hc` / `rex` / `tmux` | 终端窗格持久化、PTY 保活、原生 TUI 操作 | 终端内 TUI 或原生终端 App | **下层执行底座**：负责本地进程保活与真终端逃生舱，`mmmux` 将其标准化为统一 `SessionStream` |
| `Cursor` / `Orca` / `T3 Code` 等 | 沉浸式代码编辑、逐行 Diff 审查、Worktree 管理 | 桌面编码工作台 | **上层编码主场**：重编辑体验留在 ADE，`mmmux` 为其赋予跨机工具路由与统一安全护栏 |
| **`mmmux` + 监工台 (`/supervisor`)** | **三类 AI 入口 × 所有机器的调度、审批、唤醒与纠偏** | **你已在用的 AI + 菜单栏托盘 / Web 监工台** | **不重复造第二个通用 LLM 聊天框**：专为回合制主对话提供长任务看护、选项/权限一键放行、`Auto-Continue` 与排队追问 |

## 核心工程特性

- **双档自适应 MCP 工具集**：
  - **Consumer 档（8 工具，默认 `/mcp`）**：5 个免审批只读工具（`list_computers`、`browse_files`、`read_files`、`task_events`、`task_wait`）+ 3 个受控动作工具（`write_file`、`run_command`、`dispatch_agent`），对通用对话模型零上下文负担。
  - **完整 20 工具集（默认 `/mcp`）**：面向编码 Agent 开放确定性文件读写补丁（`mmmux_fs_*`）、Git 原语（`mmmux_git`）、受控进程会话（`mmmux_exec*`）、内置编排指南（`mmmux_skill`）、原生 `hc` 终端编排（`mmmux_inspect`、`mmmux_methods`、`mmmux_since`、`mmmux_prompt`、`mmmux_call`）以及 `task_events` / `task_wait`；需要精简 8 工具视图时可显式附加 `?profile=consumer`。
- **三层任务事件底座与零轮询唤醒**：本地守护进程仅在真实状态跳变（`working -> done | blocked | failed | idle`）时写入本地 SQLite 账本，经 `<= 280` 字节 `SecretRedactor` 脱敏后上行至云端单调 `cloud_cursor` 流；有推送通道的端走扩展 DOM / 托盘 / Webhook 毫秒级唤醒，无入站 Webhook 的云端 AI 直接调用 `task_wait` 有界长轮询，彻底告别高耗 Token 的 shell 空转轮询。
- **单二进制多入口与可读日期版本号（CalVer）**：单一原生二进制按 `argv[0]` 分发 `mm`、`mmmux`、`mmmuxd` 与 macOS 原生托盘 `mmmux.app`。版本号采用 SemVer 与 Chrome Web Store 100% 兼容的 **`vYY.MDD.BUILD`** 日期格式（如 `v26.1228.2` 代表 2026-12-28 第 2 版；1–9 月中间段为 3 位无前导零如 `v27.105.1`），一眼即可在 `mm status` 与控制台看清多台终端的版本时间差。

## 客户端支持名单与核验状态（诚实分级）

我们严格区分“已实测跑通”与“正在逐项核验”，并如实说明第三方平台的套餐、企业管理员策略与地区限制（未核验项绝不标为已支持）：

- **原生直连（OAuth 2.1 / 远程 MCP — `已验证`）**：`ChatGPT`（Pro/Business/Enterprise/Desktop，自定义 MCP 与写操作受订阅计划及工作区策略限制）、`Grok`（受套餐与地区限制）、`Perplexity`（受套餐与端侧入口限制）、`Notion AI`（受工作区计划与管理员权限限制）、`Gemini Enterprise`（受组织计划与地区限制）、`Cursor`。
- **浏览器扩展桥接（Chrome MV3 — `已验证`）**：`ChatGPT 网页版`（含 Free/Plus，无需企业版 MCP 门槛）、`Gemini 网页版`、`DeepSeek`、`豆包` —— 留在原生浏览器标签页注入 `[mmmux wake]` 回执，零套壳浏览器。
- **MCP Connector 接入（`逐项实测核验中`）**：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`（平台侧具备连接器能力，正按不同套餐与管理员权限矩阵逐一验证）。
- **个人 Bot 与更多 ADE（`逐项实测核验中`）**：`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`、`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`（详见 [AI 客户端与 ADE 接入指南](docs/i18n/zh-CN/clients.md)）。

## 30 秒快速开始

### 方式 A：一键安装并配对（日常推荐）

```bash
# 1. 安装单文件原生运行时（mm / mmmux / mmmuxd）
curl -fsSL https://mmmux.com/install.sh | sh

# 2. 登录配对本机（支持托管云端或自建端点）并查看实时状态与链路 RTT
mm login
mm status

# 3. 为本地客户端打印标准 MCP 配置，或启动守护进程并授权工作区
mm mcp --workspace ~/workspace --print-config
mmmuxd serve --cloud --workspace ~/workspace
```

日常管理常用命令：`mm computers`（查看在线机器）、`mm guard list` / `mm guard approve <id>`（终端审批）、`mm pause` / `mm resume`（本机急停与恢复）、`mm doctor`（环境自检）。

### 方式 B：0 成本 Cloudflare Worker 自托管（免绑卡）

```bash
cd edge/cloudflare
npx wrangler deploy
```

自建单租户 Worker 默认直发 `workers.dev`（无需购买域名、无需绑定信用卡，免费解锁单租户读写与命令执行），详见 [Cloudflare 自托管指南](docs/i18n/zh-CN/self-hosting.md)。

### 方式 C：从源码构建

```bash
cargo build --release
./target/release/mm --version
```

## 安全护栏、部署模式对比与隐私边界

**核心承诺：你的文件与代码始终留在你自己的机器上；默认最小权限沙箱隔离，云端零文件内容留存。**

### 1. 默认三级沙箱护栏 vs 知情同意完全访问模式（Full Access Mode）

- **默认三级沙箱模式（开箱启用）**：所有文件工具强制经由根目录至叶节点的 `openat(O_DIRECTORY | O_NOFOLLOW)` 与父目录 `(dev, ino)` 锁防符号链接逃逸；子进程执行强制 `env_clear()` 剥离继承密钥、独立 `0700` 临时目录、进程组隔离与 macOS `/usr/bin/sandbox-exec` 单工作区围栏。越界或高危写/执行自动挂起并弹出原生置顶审批卡（**`20s` 实时等待 → 自动转为 `300s` 单次绑定参数续跑票据**，深链 `mmmux://guard?approval_id=...`）。
- **知情同意完全访问模式（可选开启）**：仅当人类用户在控制台逐字确认风险披露并手输 `ENABLE FULL ACCESS`（或本机显式传入 `--full-access --i-accept-full-access-risk`）后，才为可信多机编排解除沙箱并自动补齐用户工具链 `PATH`。**一旦触发全局 Kill Switch、点击“撤销全部信任”或套餐降级，云端即时推送降权票据将所有在线机器毫秒级打回默认沙箱。**

### 2. 托管云中继 vs DIY Cloudflare 自托管诚实对比

| 对比维度 | 托管云端（`app.mmmux.com`） | DIY 自托管（`edge/cloudflare/`） |
| --- | --- | --- |
| **费用与门槛** | Free Starter（1 台免费只读体验）· Personal / Pro 订阅档（至高 5 台 + PAT + Webhook） | **`$0`**（运行于你自己的 Cloudflare Workers Free 账号，免绑卡） |
| **读写与执行权限** | Free 默认只读保护，可在同一聊天会话内热解锁写/执行 | 单租户完整开放读写与命令执行（仍受本机 `mmmuxd` 安全护栏保护） |
| **传输、P2P 与主动推送** | 多区域低延迟中继、免虚拟网卡 UDP P2P 协调、SSE/WS 实时流与 HMAC Webhook 唤醒 | 单租户出站 WSS 直连你的 Worker；不含托管多区 P2P 协调与云端 Webhook 推送 |
| **云端内容留存** | **零文件/命令/Prompt 明文留存**（仅计费/路由元数据与 `<=280B` 脱敏状态摘要） | 所有路由状态完全留在你自己的 Cloudflare Durable Object 账号内 |

### 3. 加密实现状态与诚实边界（不夸大）

- **已上线生效**：云端零明文留存校验、`Ed25519`（`verify_strict`）+ 32 字节会话 Nonce 双向设备认证、强制 TLS/`wss://`、无特权用户态 UDP P2P 探测、五元组跨传输写操作防重放（`PostSendUnknownFailClosed`）。
- **协议已就位 · 全链路升级中**：应用层端到端密文信封（`EncryptedEnvelope` 与 `noise_pubkey`）协议契约已入仓，全路径 Noise/AEAD 载荷盲转发完成全网切换前，不提前宣称“全路径零信任中继盲态已全面启用”。
- **不在 E2E 范围内的客观边界**：① 你主动授权调用工具的 AI 模型本身能看到它请求和收到的结果；② 你本机 `~/.config/mmmux/` 下保存的本地审计账本；③ 标准第三方云端 OAuth MCP 客户端经 HTTPS `/mcp` 网关接入时，受标准 MCP JSON-RPC 协议限制需在网关内存完成路由解析（仅内存透传、零明文落盘，但不同于端到端设备直连密文通道）；④ 中间网络层仍可见设备 ID、在线时间、字节量与延迟等基础连接元数据。

## 文档导航

[快速开始](docs/i18n/zh-CN/quick-start.md) · [系统架构](docs/i18n/zh-CN/architecture.md) · [AI 客户端与 ADE 接入](docs/i18n/zh-CN/clients.md) · [CLI 命令参考](docs/i18n/zh-CN/cli-reference.md) · [Chrome 浏览器扩展](docs/i18n/zh-CN/extension.md) · [Cloudflare 免费自托管](docs/i18n/zh-CN/self-hosting.md) · [安全模型与隐私策略](docs/i18n/zh-CN/security-and-privacy.md) · [目录结构、迁移与排障](docs/i18n/zh-CN/migration-and-troubleshooting.md) · [事故复盘台账](docs/postmortems/README.md)

## 参与开发与门禁校验

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
node scripts/i18n-doc-parity.mjs zh-CN
npm run build:site && npm run test:built
```

贡献代码前请阅读 [`AGENTS.md`](AGENTS.md) 与 [`CONTRIBUTING.md`](CONTRIBUTING.md)；发现安全漏洞请遵循 [`SECURITY.md`](SECURITY.md) 通过 GitHub 私密安全通告渠道提交。

## 开源协议

[MIT](LICENSE)
