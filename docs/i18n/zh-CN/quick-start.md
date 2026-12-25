# 快速开始

在一分钟内以本地模式或自部署免费 Cloudflare Worker 模式启动 `mmmux`。

## 1. 编译或安装

使用 Rust 从源码编译：

```bash
cargo build --release
```

在 macOS 上打包原生 `mmmux.app`（由单个二进制通过相对符号链接分发 `mm`、`mmmux`、`mmmuxd`、`mmmux` 与 `hm`）：

```bash
node scripts/package-mmmux-macos-app.mjs --bin target/release/mmmux --out dist/mmmux.app
```

## 2. 启动本地回环或守护进程模式

查看运行状态或启动 `mmmuxd` 守护进程：

```bash
mm status
mmmuxd serve
```

守护进程会在 `~/.config/mmmux/mmmuxd.sock`（权限 `0600`）创建本地 IPC 套接字，无需外部中继即可提供本地回环 MCP 服务。

## 3. 下一步

- 部署你自己的免费 Cloudflare Worker：[自托管部署](self-hosting.md)
- 接入 ChatGPT、Grok、Gemini、Perplexity、Notion AI 或 Cursor：[AI 客户端接入](clients.md)
- 了解 3 级本地安全护栏：[安全与隐私](security-and-privacy.md)
