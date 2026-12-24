# 自托管部署（Cloudflare）

你可以使用自己的 Cloudflare Workers Free 账号免费自托管 `mmmux`（无需绑卡，完整开放读写与命令执行能力）。

## 1. 部署你的 Worker

自托管 Worker 源码位于 `edge/cloudflare/`：

```bash
cd edge/cloudflare
npx wrangler deploy
```

将 `edge/cloudflare/wrangler.toml` 中的 `OAUTH_ISSUER` 修改为你的 `https://your-worker.workers.dev` 域名（或自定义域名）。

### 最小权限 Token 与可选 R2 / 自定义域名

- **引导凭据**：仅申请最小权限 Cloudflare API Token（仅含 `Workers Routes Write` 与 `Workers Scripts Write`），不默认申请 R2 权限（`R2` 为可选大文件接力，核心安装无需绑卡）。
- **免域名默认**：默认使用 `workers.dev` 子域即可完成部署，无需提前拥有域名；若后续绑定自定义域名（Custom Domain），可使用单次、仅限目标 Zone 的 `DNS Write` 临时凭据，并在切换后立即在 Cloudflare 控制台吊销。

## 2. 接入工作站

将设备引导并配对到你的 Worker 地址：

```bash
mm worker bootstrap --edge-url https://your-worker.workers.dev
mm status
```

工作站全部通过出站 WSS 主动连接你的 Worker，本机不开放任何公网入站端口。

## 3. 可选托管中继

如果你不想自行部署 Worker，也可以将兼容客户端指向外部托管中继（如 `https://app.mmmux.com/mcp`），并随时在扩展设置中切回 `diy_cloudflare` 自托管模式。
