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

**你已有的每一个 AI，安全连上你的每一台电脑。**

`mmmux` 将 **N 类 AI 入口 × M 台异构机器与内核**（`hc → rex → tmux → mm-native`）收敛为一条零信任控制与监工窄腰。保留你已在付费的 AI 订阅、真实浏览器标签页与本地编码工具——**默认只读保护、写前结构化审批、完工主动唤醒、全程零公网入站端口**，MIT 开源并支持 Cloudflare Workers 免费自托管。

## 四大核心卖点

1. **任意 AI 共享同一现场** — 早手机 Bot 派单、午网页 Gemini 审代码、晚 Mira / Cursor / NSH 工作台接管：换大脑不丢手脚，任务上下文与 `SessionGraph` 始终同源。
2. **主动唤醒与一步复合快照** — 单调游标 `task_events` + 复合快照 `mmmux_inspect` + `[mmmux wake]` 与 `mm wake-hook`，省一半以上主对话步数与 Token，彻底告别空转轮询。
3. **私人算力零信任护栏** — 零公网入站端口、默认只读、写前审批（`20s → 300s`）、细粒度 PAT 目录/工具隔离、`<= 280B` `SecretRedactor` 凭据脱敏与云端零明文、一键 Kill Switch。
4. **多内核选装与 `mm` 全兜底** — 按 `hc → rex → tmux → mm-native` 自动协同；装任意一个外部复用器就能跑，零外部复用器也开箱即用。

## 三类日常入口并行协作（不是三选一）

`mmmux` 既不是又一个独立 AI 聊天壳，也不是套壳浏览器。三类入口共享同一批工作站、`SessionGraph`、本地文件与安全护栏：

| 入口阶梯 | 代表入口 | 适合谁 | 核心工作流 |
| --- | --- | --- | --- |
| **Tier 1 · 个人 Bot**<br>*(长期陪跑，整段托管)* | `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` | 独立开发者、管理者、多机玩家——希望托管整段目标并随时验收 | 跨机派发研发或巡检任务，完工/遇阻通过签名 HMAC `[mmmux wake]` 主动回执；配合原生审批卡与全局 Kill Switch 放心放权 |
| **Tier 2 · 对话 Chat**<br>*(零新 App，原生标签页)* | `ChatGPT`、`Grok`、`Gemini`、`Perplexity`、`Notion AI`、`DeepSeek`、`豆包` | 写作者、运营、研究者、日常订阅用户——**明确不走套壳浏览器路线** | 原生 OAuth 2.1 MCP 直连或 Chrome MV3 `26.1228.22` 扩展桥接（默认 `SemiAutoDraft` / 空闲 `AutoSendWhenIdle`）；先免费只读，需写入时会话内热解锁 |
| **Tier 3 · 开发 ADE**<br>*(编码主场，跨机指挥)* | `Cursor`、`Mira`、`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline` | 多机并行与多分支协作的工程师 | 接入统一 `/mcp` 端点（21 工具集），无损透传自有 Skill 与外部 MCP；跨机协同 `hc`、`rex`、`tmux` 或 `mm-native` |

> **历史消息接力与状态分组**：`mmmux` 支持已接入入口间的任务历史消息接力，所有设备与窗格统一按 **`Needs input`（待处理置顶） / `Working` / `Done`** 分组呈现。接力范围严格以实际已接入并通过实测的入口为准，不夸大为全平台聊天记录自动无损同步。

## 分层窄腰架构

`mmmux` **不强制替代** `hc`（`herdr`）、`rex`、`tmux` 或你的 IDE/ADE，而是作为零信任控制窄腰统一纳管，并在零外部复用器时通过内置 `mm-native` 全兜底：

```text
  N 类 AI 入口                              零信任控制与监工窄腰                         M 台异构机器

  +-------------------------------+
  | Tier 1 · 个人 Bot             |---┐
  |   Muse / GrokBot /            |   |      +-----------------------------------+       +-------------------------+
  |   ChatGPT Dot / Gemini Agent  |   |      |               mmmux               |       | direct_enrolled         |
  +-------------------------------+   |      | OAuth 2.1 / 本地回环 / P2P / WSS  |------>|   独立 mmmuxd (mac/lin) |
  | Tier 2 · 对话 Chat            |---+----->| 三级护栏 · 20s->300s 审批续跑票据 |       +-------------------------+
  |   ChatGPT / Grok / Gemini /   |   |      | SessionGraph · [mmmux wake]       |       | bridged_via_hc          |
  |   Perplexity / DeepSeek / 豆包|<--+------| mm wake-hook · Kill Switch        |<------|   mm runtime adopt      |
  +-------------------------------+   |      +-----------------+-----------------+       +-------------------------+
  | Tier 3 · 开发 ADE             |---┘                        |                         | NSH 工作台              |
  |   Cursor / Mira / Orca /      |                            v                         |   <Tray> + <Window>     |
  |   Antigravity / Codex / Cline |          +-----------------------------------+       +-------------------------+
  +-------------------------------+          |  hc -> rex -> tmux -> mm-native   |
                                             | 多内核选装协同 + 内置全兜底       |
                                             | 无损接管 · VT 真终端逃生舱        |
                                             +-----------------------------------+
```

## 三条清晰接入与选型路径

- **路径 1 · WebChat / 云端 Bot 30 秒破冰漏斗**：安装单二进制运行时，用 `mm login` 完成首机配对，30 秒内从原生网页标签页或云端 Bot 跑通第一次只读调用 → [快速开始](docs/i18n/zh-CN/quick-start.md)
- **路径 2 · 与 `Mira` / `Orca` / `Cursor` 等本地重客户端组合范式**：诚实对比单机 `Mira + hc` 与 `Mira + mmmux + hc`——跨 AI 产品接力、多机细粒度 PAT 隔离、无 `hc` 异构机器纳管、`mm wake-hook` 主动回传、`direct_enrolled` vs `bridged_via_hc` 拓扑融合与 NSH `Needs input` 全局监工 → [AI 客户端与 ADE 接入](docs/i18n/zh-CN/clients.md)
- **路径 3 · 安全白皮书、自托管与 M1/M2 路线图**：查阅三方数据留存对照（本地 vs 托管 Relay 零明文 vs DIY Cloudflare），零成本自托管，并追踪 M1 → M2 演进 → [安全与隐私](docs/i18n/zh-CN/security-and-privacy.md) · [自托管部署](docs/i18n/zh-CN/self-hosting.md) · [架构与路线图](docs/i18n/zh-CN/architecture.md)

## 客户端支持名单与核验状态

- **原生直连（OAuth 2.1 / 远程 MCP — `已验证`）**：`ChatGPT`（Pro/Business/Enterprise/Desktop，自定义 MCP 与写操作受计划及工作区策略限制）、`Grok`（受套餐与地区限制）、`Perplexity`（受套餐与端侧入口限制）、`Notion AI`（受工作区计划与管理员策略限制）、`Gemini Enterprise`（受组织计划与地区限制）、`Cursor`。
- **浏览器扩展桥接（Chrome MV3 `26.1228.22` — `已验证`）**：`ChatGPT 网页版`（含 Free/Plus）、`Gemini 网页版`、`DeepSeek`、`豆包` —— 留在原生浏览器标签页，零套壳浏览器。
- **MCP Connector 接入（`逐项实测核验中`）**：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`。
- **个人 Bot 与更多 ADE（`逐项实测核验中`）**：`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`、`Mira`、`Antigravity`、`Codex`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`、`Cline`（详见 [AI 客户端与 ADE 接入](docs/i18n/zh-CN/clients.md)）。

## 30 秒快速开始

```bash
# 1. 安装单文件原生运行时（mm / mmmux / mmmuxd）
curl -fsSL https://mmmux.com/install.sh | sh

# 2. 登录配对本机，查看实时延迟与多内核状态
mm login
mm status

# 3. 启动守护进程，或零成本自托管 Cloudflare Worker（免绑卡）
mmmuxd serve --cloud --workspace ~/workspace
cd edge/cloudflare && npx wrangler deploy
```

从源码构建：`cargo build --release && ./target/release/mm --version`。

## 安全对比：本地留存 vs 托管中继 vs DIY 自托管

| 对比维度 | 本地留存（`mmmuxd`） | 托管云中继（`app.mmmux.com`） | DIY 自托管（`edge/cloudflare/`） |
| --- | --- | --- | --- |
| **驻留与门槛** | 仅存你的工作站（`~/.config/mmmux/`，IPC `0600`） | 多区域中继 + OAuth 2.1 Hub（提供只读免费起步档） | MIT 开源，Cloudflare Workers Free（免绑卡） |
| **云端内容留存** | 完整本地文件、PTY 缓冲与 SQLite WAL `SessionGraph` | **零明文留存**（`content_retained: false`；仅路由元数据与 `<= 280B` 脱敏跳变摘要） | 最小路由元数据留在自有 Durable Object 账号内 |
| **护栏与拓扑** | `openat(O_DIRECTORY \| O_NOFOLLOW)`、`env_clear()`、`sandbox-exec`、Kill Switch | 细粒度 PAT（设备/目录/工具）、审批挂起、P2P 协调与 Wake Router | 单租户出站 WSS（`device_rank = 1`）+ 完整本机 `mmmuxd` 护栏 |

## M1 → M2 路线图摘要

- **M1（总架构师已签收）**：中性色设计令牌（`2.2.0-neutral`：浅色 `#f5f6f7 / #eef0f2 / #ffffff`，深色 `#0e1012 / #14171a / #181b1f`，品牌绿严格收敛至主按钮与关键激活态）、`SessionKernel` + `SessionGraph` SQLite WAL、进程内 `mm-native` 兜底、`mm wake-hook` 本地主动回调、`direct_enrolled` vs `bridged_via_hc` 拓扑融合（`mm runtime adopt`）、真实 WSS `SupervisorActionDispatchV2` 与 6 棵 `mm` 兜底命令树。
- **M2（规划中）**：`rex` Server API 与 `tmux -CC` + TOML 屏幕规则、独立常驻 `mmmux-pty-sidecar`，以及 NSH `<Window id="main">` 工作台 + 6 个标准基础组件 + `<Canvas>` VT 终端逃生舱。

完整签收规范见 [`docs/architecture/multi-kernel-nsh-workbench.md`](docs/architecture/multi-kernel-nsh-workbench.md)。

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
