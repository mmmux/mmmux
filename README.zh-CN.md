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

**将任意支持 MCP 的云端 Agent、聊天工具、AI IDE 或 ADE 安全接入你自己的电脑 —— 免费开源、可自托管、零公网入站端口。**

- **黄金推荐范式 — 云端主力 Agent + `mmmux` + 本机 Coding Agent/算力**：由云端总控大脑（**Gemini Agent**、**Claude / Claude Duet**、**ChatGPT Dots**、**Grokbot**、**Muse**）在手机或网页端统筹规划、拆单与裁决，由 `mmmux` 调度本机算力并在完工/阻塞时主动推送 `[mmmux wake]` 回执，零空转闭环。
- **三类入口阶梯**：
  1. **Tier 1 · 云端自治 Agent 与 Bot（最推荐主力）**：`Gemini Agent`、`Claude / Claude Duet`、`ChatGPT Dots`、`Grokbot`、`Muse`，通过 Engine 1 OAuth 2.1 MCP + Webhook Wake + 桌面监工台实现跨机并行。
  2. **Tier 2 · 普通回合制 Web Chat**：`ChatGPT`、`Claude`、`Gemini`、`DeepSeek`、`Grok`，通过 Engine 2 浏览器扩展（默认 `SemiAutoDraft` 草稿 / 严格空闲自动发送 `AutoSendWhenIdle`）+ 桌面监工台协同 —— **明确不走套壳浏览器路线**。
  3. **Tier 3 · 本地 IDE / ADE / CLI**：`Cursor`、`Claude Code`、`Codex`、`Antigravity`、`Trae`、`Qoder`、`Orca`、`T3 Code`、`BB`，接入 Pro `18` 工具跨机 P2P / 中继（见 [客户端与 ADE 接入](docs/i18n/zh-CN/clients.md)）。
- **最大化已有 Token 价值**：云端包月订阅专注总控规划，本地模型与 Agent 并行执行与交叉审计；紧凑 inbox + `[mmmux wake]` + 监工台原地解阻塞极大压缩主对话上下文消耗。
- **开箱即用、免费可自托管** — 支持本机回环直连，也可部署到你自己的免费 Cloudflare Worker（`edge/cloudflare`），零公网入站端口。
- **单个 Rust 二进制多入口** — `mm` / `mmmux` CLI、`mmmuxd` 后台守护进程与原生 macOS `mmmux.app` 托盘（`NSH`），配合无网卡用户态 P2P（零 `utun` / 零 `WinTun`）与确定性 3 级本地安全护栏。

---

## 架构链路（与 `herdr` / `rex` / `tmux` 上下层配合）

`mmmux` **不替代**你的终端复用器（`tmux` / `herdr` / `rex`）或 IDE，而是上下层配合：

```text
  已支持的 Chat Agent                     调度审批与执行底座                         你的每一台设备
  (原生直连 + 扩展桥接)
  +-------------------------+           +-----------------------------+          +----------------------+
  | Muse                    |           |            mmmux            |          | 开发电脑 (Dev Mac)   |
  | GrokBot                 | --------> |  模型 x 机器 路由与授权层   | -------> +----------------------+
  | Gemini                  |   指令    |  默认只读 / 写操作审批卡    |  安全范围 | 办公电脑 (Work PC)   |
  | Claude / ChatGPT / ...  | <-------- |  菜单栏一键全断 Kill Switch | <------- +----------------------+
  +-------------------------+   回执    +--------------+--------------+   状态    | 云服务器 (VPS)       |
   * 原生直连: Claude, Grok,                           |                         +----------------------+
     Perplexity, Notion,                               v
     Gemini Enterprise, Cursor          +-----------------------------+
   * 扩展桥接: ChatGPT, Gemini          |     herdr / rex / tmux      |
     网页版, DeepSeek, 豆包             |  执行底座 (不替代)          |
                                        |  会话保活 / Pane 状态感知   |
                                        |  真终端交互逃生舱           |
                                        +-----------------------------+
```

- **左侧（已支持的 Chat Agent）**：复用你已经付费的聊天入口，严格按实测支持清单限定（原生直连 + 浏览器扩展桥接），不写成无条件任意。
- **中间（`mmmux` + `herdr / rex / tmux`）**：`mmmux` 负责**模型 × 机器的调度与安全审批**（默认只读、写操作先弹卡确认、一键全断）；`herdr / rex / tmux` 继续作为**执行底座**负责长任务保活、pane 状态感知与真终端交互。
- **右侧（你的设备）**：文件与项目状态始终留在你自己的开发电脑、办公电脑与 VPS 本地，按需读取与操作。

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
