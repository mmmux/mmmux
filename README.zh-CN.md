# mmmux

<p align="center">
  <strong>MM MUX</strong> — <em>不是终端。超越终端，超越多路复用。</em>
</p>

<p align="center">
  <a href="https://mmmux.com">mmmux.com</a> · <a href="#快速开始">快速开始</a> · <a href="docs/i18n/zh-CN/quick-start.md">文档</a> · <a href="https://github.com/mmmux/mmmux/releases">发布</a>
</p>

<p align="center">
  <a href="README.md">English</a> · 简体中文
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-666666?labelColor=333333" alt="MIT license" /></a>
</p>

---

**左边三类入口，中间一条链路，右边你的所有机器。**

把你已经在用的个人 Bot、对话 Chat 和开发 ADE 接到你自己的每一台电脑上 —— 默认只读、写前审批、已做历史消息接力，免费开源、可自托管、零公网入站端口。

## 左侧三类入口（并行协作，不是三选一）

同一个人一天里可以三类并行：早上 **个人 Bot** 巡检派活，白天 **对话 Chat** 写稿查资料，晚上 **开发 ADE** 改代码跑部署 —— 同一台机器、同一份文件、同一段历史，入口随时换，机器与上下文不搬家。

| 类别 | 代表入口 | 适合谁 | 典型场景 |
|---|---|---|---|
| **1. 个人 Bot**（长期陪跑，整段托管） | `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` | 个人用户、独立创作者、管理者、多机玩家——想把一整件事托管出去的人 | 盯开发进度并验收推进、巡检服务器与节点、跨机器派活后回来汇报（审批卡、信任目录、Kill Switch、活动日志对这类最重要） |
| **2. 对话 Chat**（已付费订阅，小白入口） | `Grok`、`ChatGPT`、`Gemini`、`Perplexity`、`Notion AI` | 小白用户、写作者、学生、运营、研究者——不装新 app，直接复用日常聊天窗 | 读整本稿子提意见、整理报表生成周报、多模型交叉核对本地文件；免费只读先体验，触发写操作会话内热解锁 |
| **3. 开发 ADE**（编码主场，跨机指挥） | `Cursor`、`Antigravity`、`Codex` | 开发者、独立开发者、小团队——机器不止一台、任务不止一条线的人 | 本地 ADE 指挥 VPS 跑测试与部署、改代码同时查服务器日志、长任务在 `herdr`/`tmux` 保活（不替代 ADE 的 diff/worktree/编辑器体验，补跨机与跨入口） |

> **三类入口阶梯（`Tier 1` 个人 Bot · `Tier 2` 对话 Chat · `Tier 3` 开发 ADE）、`Wake Router`（`[mmmux wake]` 主动唤醒）与不走套壳浏览器路线**：网页对话留在原生浏览器标签页，绝不造套壳浏览器。

> **历史消息接力与多 Chat 并行**：`mmmux` 已实现历史消息接力，支持 chat 侧无缝切换与多 chat 并行（配合 `Needs input` / `Working` / `Done` 状态分组，并行不乱）。接力范围以实际已接入入口与实测口径为准，不夸大为所有平台全历史自动同步。

## 架构链路（与 `herdr` / `rex` / `tmux` 上下层配合）

`mmmux` **不替代** `tmux` / `herdr` / `rex` 或你的 ADE/IDE，而是上下层配合：

```text
  左侧：三类入口                           中间：调度审批与执行底座                     右侧：你的所有机器

  +-------------------------------+
  | 1. 个人 Bot                   |---┐
  |    Muse / GrokBot /           |   |      +---------------------------------+       +--------------------+
  |    ChatGPT Dot / Gemini Agent |   |      |             mmmux               |       | 开发电脑           |
  +-------------------------------+   |      | 调度 · 授权 · 审批 · 历史接力   |------>|  (Dev Mac / Linux) |
  | 2. 对话 Chat                  |---+----->| 默认只读 · 一键全断 Kill Switch |       +--------------------+
  |    Grok / ChatGPT / Gemini /  |   |      +----------------+----------------+       | 办公电脑           |
  |    Perplexity / Notion AI     |<--+------                 |                |<------|  (Work PC / Laptop)|
  +-------------------------------+   |                       v                |       +--------------------+
  | 3. 开发 ADE                   |---┘      +---------------------------------+       | 云服务器 / VPS     |
  |    Cursor / Antigravity /     |          |       herdr / rex / tmux        |       |  (长任务 / 部署)   |
  |    Codex                      |          | 执行底座（上下层配合，不替代）  |       +--------------------+
  +-------------------------------+          | 会话保活 · working/done/blocked |
                                             | 真终端交互逃生舱                |
                                             +---------------------------------+
```

## 诚实对比与能力边界

| 工具层 | 复用对象 | 界面在哪 | 与 `mmmux` 的关系 |
|---|---|---|---|
| `tmux` / `herdr` / `rex` | 终端会话、agent pane、后台长任务 | 终端内 TUI 或原生终端 app | **上下层配合（执行底座）**：它们管会话保活与真终端交互，`mmmux` 管跨入口调度与审批 |
| IDE / ADE（`Cursor`、`Orca`、`T3 Code` 等） | 编码编辑、逐行 diff 批注、worktree 隔离 | 独立编码工作台 | **互补不替代**：重编码编辑体验仍是它们的主场，`mmmux` 补跨机与跨入口协作 |
| **`mmmux`** | **左三类入口（Bot / Chat / ADE）× 你的所有机器** | **你已经在用的 Bot / Chat / ADE** | **调度授权、审批护栏、历史消息接力、Chat 无缝切换与多 Chat 并行**（接力范围以已接入实测入口为准，不夸大为全平台全历史自动同步） |

## 支持名单与实际支持面（分开标注）

原生直连、扩展桥接与规划中项严格分开标注，并如实注明各平台的订阅计划、工作区权限与地区限制；未实测支持的条目不写成已支持，`ChatGPT Dot`、`Gemini Agent` 等名称以各厂商官方发布与品牌规划为准。

- **原生直连（OAuth / 远程 MCP，已验证）**：`ChatGPT`（Pro/Business/Enterprise/Desktop，自定义 MCP 与写操作受计划与工作区权限限制）、`Grok`（受订阅计划与地区限制）、`Perplexity`（受计划与端侧入口限制）、`Notion AI`（受工作区套餐与管理员策略限制）、`Gemini Enterprise`（受组织计划与地区限制）、`Cursor`
- **扩展桥接（浏览器扩展，已验证）**：`ChatGPT 网页版`（含 Free/Plus，免高阶 MCP 计划门槛）、`Gemini 网页版`、`DeepSeek`、`豆包`
- **支持 MCP Connector · 规划中 / 逐项核验中（未标为已支持）**：`Mistral Le Chat`、`Manus`、`Microsoft Copilot Studio`、`Slackbot`（均具备或开放 MCP 连接器能力，受对应平台套餐、管理员权限与地区开放范围限制，正逐项实测核验）
- **个人 Bot 与开发 ADE · 规划中 / 逐项核验中**：`Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent`、`Antigravity`、`Codex`（详见 [客户端与 ADE 接入](docs/i18n/zh-CN/clients.md)）

## 快速开始

在本地运行或部署到你自己的 Cloudflare Worker（Workers Free 免费免绑卡）：

```bash
# 1. 编译或安装原生二进制
cargo build --release

# 2. 检查状态或启动守护进程
mm status
mmmuxd serve
```

- **本机直连**：直接将本地 MCP 客户端指向 `mmmuxd`。
- **远程 / 多机自托管**：将 [`edge/cloudflare`](edge/cloudflare/README.md) 部署到你自己的 Cloudflare Workers Free 账号，工作站通过出站 WSS 注册接入（零公网入站端口）。
- **托管中继（可选）**：也可按需连接外部托管中继服务（如 [`mmmux.com`](https://mmmux.com)）。

## 安全与隐私（端到端加密与诚实边界）

**一句人话：** **你的数据只有你和你授权的 AI 能看，中间通道只搬运看不懂的密文，云端零明文留存。**

### 实现状态（与当前代码逐项核对）

- **云端零明文留存（`已实现`）**：文件始终留在你的本地电脑；云端审计、漏斗统计与唤醒事件强制零明文校验（服务端直接拒绝携带路径、内容、令牌等明文字段），中继不落盘保存文件内容、命令、历史消息与工具结果。
- **Ed25519 双向身份校验 + 强制 WSS/TLS + P2P 直连优先（`已实现`）**：设备间采用 `Ed25519`（`verify_strict`）与 32 字节临时会话 nonce 双向校验身份，优先走用户态 UDP P2P 直连，非本机禁止明文 `ws://`。
- **应用层端到端密文转发（`升级中 · 协议契约已就位`）**：密钥仅保留在用户设备与已授权端侧入口之间，云端不持有可解密的明文密钥、中继只转发密文。协议层 `EncryptedEnvelope` 与 `noise_pubkey` 契约已落地，全链路应用层 Noise/AEAD 载荷加密正在实现中，上线前不提前标为已全面启用。
- **本地安全护栏（`已实现`）**：默认只读限定目录、写操作与命令先弹审批卡、菜单栏一键 Kill Switch 全断、本地留痕可查。

### 诚实边界（不夸大）

- **中间通道仍可见的元数据**：设备在线状态、连接时间、流量大小与时序、路由所需设备 ID、账号与订阅状态。
- **不在 E2E 范围内的部分**：① 你主动授权的 AI 入口本身能看到它请求和收到的内容；② 目标设备本地保存的活动日志；③ 第三方云端标准 OAuth MCP 入口经云端 HTTPS 网关转发时，受标准 MCP 协议所限需在网关侧完成路由解析（仅内存透传、零云端明文落盘，但不同于端侧密文转发）。

## 文档

[快速开始](docs/i18n/zh-CN/quick-start.md) · [系统架构](docs/i18n/zh-CN/architecture.md) · [自托管（Cloudflare）](docs/i18n/zh-CN/self-hosting.md) · [AI 客户端接入](docs/i18n/zh-CN/clients.md) · [浏览器扩展](docs/i18n/zh-CN/extension.md) · [CLI 参考](docs/i18n/zh-CN/cli-reference.md) · [安全与隐私](docs/i18n/zh-CN/security-and-privacy.md) · [迁移与排障](docs/i18n/zh-CN/migration-and-troubleshooting.md)

## 开发与校验

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

修改代码前请先阅读 [`AGENTS.md`](AGENTS.md)，提交 Issue 或 PR 前请阅读 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

## 开源协议

[MIT](LICENSE)
