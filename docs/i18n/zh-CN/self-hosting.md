# 自托管部署（Cloudflare）

你可以使用自己的 Cloudflare Workers Free 账户零成本自托管 `mmmux`（无需绑卡，支持单机完整读/写/执行）。

## 1. 部署 Worker

自托管 Worker 代码位于 `edge/cloudflare/`：

```bash
cd edge/cloudflare
npx wrangler deploy
```

请将 `edge/cloudflare/wrangler.toml` 中的 `OAUTH_ISSUER` 修改为你的 `https://your-worker.workers.dev` 域名（或你自己的 Custom Domain）。

### 最小权限 Token 与可选 R2 / 自定义域名

- **引导凭据**：仅需创建一个包含 `Workers Routes Write` 与 `Workers Scripts Write` 权限的最小范围 Cloudflare API Token（切勿写入浏览器存储；默认不启用 R2，核心部署无需绑卡）。
- **零域名默认方案**：默认直接使用 `workers.dev`，无需用户提前拥有域名。若后续挂载 Custom Domain，可临时创建仅限目标 Zone 的一次性 `DNS Write` Token，并在切换完成后立即在 Cloudflare 控制台吊销。

## 2. 连接工作站

向你的 Worker 地址完成设备引导与配对：

```bash
mm worker bootstrap --edge-url https://your-worker.workers.dev
mm status
```

所有工作站连接均由本地主动向外发起 WSS 长连接，无需开放任何入站防火墙端口。

## 3. 部署模式对比

| 模式 | 设备数 | 工具能力 | 中继与存储 | 说明 |
| --- | --- | --- | --- | --- |
| **自建 Cloudflare Worker** | 1（`device_rank = 1`） | 完整读/写/执行 | 你自己的 Cloudflare 账号 | 免费（Cloudflare Workers Free 额度，无需绑卡） |
| **官方托管（免费起步档）** | 1 | 只读（`consumer` 门禁） | `https://app.mmmux.com/mcp` | 零明文路由，无需绑卡 |
| **官方托管（扩展档）** | 多机 + P2P | 全量 25 工具，含 `mmmux_tell`、`task_events` 与 `task_wait` | 多区域托管中继 + Wake Router | 官方托管服务 |

你可以随时在扩展设置中将端点在 `https://app.mmmux.com/mcp` 与 `diy_cloudflare` 模式之间自由切换。完整的三方安全与驻留对照表（本地留存 vs 托管 Relay 零明文 vs DIY 自托管）见 [安全与隐私](security-and-privacy.md)。
