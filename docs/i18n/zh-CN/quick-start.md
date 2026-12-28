# 快速开始

不到一分钟即可在本地运行 `mmmux`（`26.1228.2`，CalVer `YY.MDD.BUILD`）或连接你的 AI 客户端。

## 1. 构建或安装

在 macOS 或 Linux 一键安装预编译发布版：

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

## 2. 启动本机回环或守护进程模式

查看运行状态（含 CalVer 构建日期与实时 Relay `rtt`）或启动 `mmmuxd` 守护进程：

```bash
mm status
mmmuxd serve
```

守护进程会在 `~/.config/mmmux/mmmuxd.sock`（`0600`）绑定本机 IPC Socket，自动探测本机 `hc` / `rex` / `tmux` 后端，并在配对后上报实时工作站清单（`workspaces`、`runtimes`、`hc_terminals`）。

## 3. 下一步

- **四类客户端覆盖**：接入云端自治 Agent（Gemini、Claude、ChatGPT、Grok）、回合制 Web Chat（Engine 2 Chrome MV3 扩展）、本机 IDE/CLI MCP 客户端（Cursor、Antigravity、Trae、Cline、Claude Code、Codex）或自托管 Cloudflare Worker：[客户端接入](clients.md)
- 部署你自己的免费 Cloudflare Worker：[自托管部署](self-hosting.md)
- 了解三层安全护栏与完全访问模式边界：[安全与隐私](security-and-privacy.md)
