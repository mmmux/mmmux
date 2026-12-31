# 快速开始

在 30 秒内完成 `mmmux`（`26.1228.36`，CalVer `YY.MDD.BUILD`）安装配对，并接入你的网页聊天或云端 Bot。

## 1. 安装或构建

在 macOS 或 Linux 一键安装预编译单二进制运行时：

```bash
curl -fsSL https://mmmux.com/install.sh | sh
```

或使用 Rust 从源码编译：

```bash
cargo build --release
```

在 macOS 上打包原生 `mmmux.app` 应用包（同一份二进制同时链接 `mm`、`mmmux` 与 `mmmuxd`）：

```bash
node scripts/package-mmmux-macos-app.mjs --bin target/release/mmmux --out dist/mmmux.app
```

## 2. 配对并启动多内核守护进程

配对工作站、查看实时中继 RTT 与 CalVer 构建日期，或直接启动 `mmmuxd`：

```bash
mm login
mm status
mmmuxd serve
```

守护进程会在 `~/.config/mmmux/mmmuxd.sock`（`0600`）绑定本机 IPC Socket，并按 `hc` → `rex` → `tmux` → `mm-native` 优先级自动探测本机内核。即使**零外部复用器**，内置 `mm-native` 兜底内核也可开箱运行会话与命令。

## 3. 路径 1：WebChat / 云端 Bot 30 秒破冰漏斗

1. **原生 OAuth MCP（Tier 1 与直连 Tier 2）**：在 `Muse`、`GrokBot`、`ChatGPT Dot`、`Gemini Agent` 或支持直连的 `ChatGPT`、`Grok`、`Perplexity`、`Notion AI`、`Gemini Enterprise`、`Cursor` 中填入 `https://app.mmmux.com/mcp`（或你的自建 Worker `/mcp`）并确认配对码。
2. **原生浏览器标签页（零套壳浏览器）**：针对 `ChatGPT Web`、`Gemini Web`、`DeepSeek` 与 `Doubao`（豆包），安装 Chrome MV3 `26.1228.36` 扩展即可在原生标签页接收 `[mmmux wake]` 回执（默认 `SemiAutoDraft` / 空闲态 `AutoSendWhenIdle`）。
3. **第一次只读调用**：让 AI 调用 `list_computers` 或 `mmmux_inspect`。授权工作区内只读调用立即可用；写操作与命令执行自动挂起等待本地显式审批（`20s` 实时等待 → `300s` 单次续跑票据）。

## 4. 选择下一步路径

- **路径 2 — 本地重客户端组合（`Mira` / `Orca` / `Cursor`）**：诚实对比 `Mira + hc` 与 `Mira + mmmux + hc`、`mm wake-hook` 及 `direct_enrolled` / `bridged_via_hc` 拓扑融合：[客户端与 ADE 接入](clients.md)
- **路径 3 — 安全白皮书与免费自托管**：本地留存 vs 托管 Relay 零明文 vs DIY Cloudflare 三方透明对照：[安全与隐私](security-and-privacy.md) · [自托管部署](self-hosting.md)
- **架构与 M1/M2 路线图**：`SessionKernel`、`SessionGraph`、NSH 中性色工作台与 6 棵 `mm` 兜底命令树：[系统架构](architecture.md)
