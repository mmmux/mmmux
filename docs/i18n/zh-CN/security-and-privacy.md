# 安全与隐私

无论由哪个 AI 模型、执行内核或传输链路发起调用，`mmmux` 都在本地强制执行确定性零信任边界。

## 1. 工作区与执行隔离

- **逐层 `openat` 防逃逸**：文件工具（`fs_list`、`fs_grep`、`fs_read`、`fs_write`、`fs_edit`）均使用 `O_DIRECTORY | O_NOFOLLOW` 与父目录 `(dev, ino)` 变更锁，阻断符号链接与 TOCTOU 越界。
- **沙箱化命令执行**：执行子进程前执行 `env_clear()` 清除环境变量、创建 `0700` 随机独立临时目录、启用 `process_group(0)` 进程组监管，并在 macOS 上通过 `/usr/bin/sandbox-exec` 限制单工作区写权限与敏感路径读取。

## 2. 3 级本地安全护栏与急停开关

- **Tier 1**：已授权工作区目录内的安全操作快速放行。
- **Tier 2**：绑定路径通配符、动作动词与有效期/次数预算的受限自动化规则。
- **Tier 3**：原生 `NSH` 置顶审批卡（`20s` `approval_hold_v2`、单次规范参数 `5` 分钟 / `300s` 授权）以及由 `(daemon_instance_id, kill_switch_epoch)` 严格定序的一键 **Kill Switch**。

## 3. 凭据边界

网页端与浏览器扩展绝不持有长期本地工作站凭据。本地 IPC 套接字强制 `0600` 权限，远程中继连接强制使用 `wss://`。细粒度 PAT 可按调用方精确隔离允许的设备、目录范围与 MCP 工具。

## 4. Chrome 扩展权限披露

可选 Chrome MV3 `26.1228.37` 扩展仅声明侧边栏控制中心、本地 Native IPC 回退与受控 WebChat 标签页路由所需的最小权限：

- `storage`：保存扩展配置、端点模式与本地会话状态。
- `scripting`：在受支持的 WebChat 源站上注入并协调内容脚本。
- `alarms`：在 MV3 Service Worker 中调度唤醒/重连与队列健康检查。
- `nativeMessaging`：通过本机 Native Messaging 宿主桥接工作站 `mmmuxd` 本地 IPC。
- `debugger`：仅对归属 mmmux 的受控页面附加固定集合的 DevTools 命令，不读取无关浏览历史。
- `sidePanel`：渲染 mmmux 侧边栏控制中心界面。

## 5. 安全白皮书：本地留存 vs 托管 Relay 零明文 vs DIY 自托管

| 对比维度 | 本地留存（`mmmuxd`） | 托管云端中继（`app.mmmux.com`，零明文） | DIY Cloudflare 自托管（`edge/cloudflare/`） |
| --- | --- | --- | --- |
| **数据驻留** | 仅存工作站本机（`~/.config/mmmux/`，IPC `0600`，SQLite WAL `SessionGraph`） | 多区域中继 + OAuth 2.1 Hub（`content_retained: false`） | 你自己的 Cloudflare Durable Object 账号（Workers Free，无需绑卡） |
| **可见元数据** | 完整文件、PTY 缓冲、本地审计账本与脱敏摘要 | 设备 ID、`conn_epoch`、流量与延迟计数、经 `SecretRedactor` 脱敏且 `<= 280B` 的状态跳变 | 仅在你自己的 Cloudflare 账号内留存最小路由元数据 |
| **云端永不留存** | 不适用（严格留在设备本地） | 文件正文、代码 Diff、命令参数、提示词明文、原始终端输出 | 文件正文、代码 Diff、命令参数、提示词明文、原始终端输出 |
| **访问与隔离** | `openat`、`env_clear()`、`sandbox-exec`、单调 Kill Switch 纪元 | 细粒度 PAT（设备/目录/工具）、审批挂起与即时撤销推送 | 单租户出站 WSS（`device_rank = 1`）+ 完整本机 `mmmuxd` 护栏 |
| **传输与唤醒** | 本地 UDS（`mmmuxd.sock`）、回环 SSE（`/v2/events/stream`）与 `mm wake-hook` | 多区域中继、免网卡 UDP P2P 信令、托管 SSE/WS 推送与 HMAC Webhook | 仅单租户出站 WSS；不含托管多区域 P2P 汇聚与托管推送服务 |

### 加密演进与 4 项非 E2E 诚实边界

- **M1 监工动作下发协议（`SupervisorActionDispatchV2`）**：自由文本 `Steer` 指令使用设备级 Noise/Relay 会话密钥加密封包；无正文枚举动作（`Approve`、`Deny`、`Stop`、`Interrupt`、`SelectOption`、`SetAutoContinue`）经受鉴权 WSS/TLS 传输，并校验 `instruction_sha256` 与 `kill_switch_epoch_hint`。Hub 入队后立即丢弃内存明文（`content_retained: false`）。
- **4 项非 E2E 诚实边界**：（1）你主动授权的 AI 模型本身能看到其请求与收到的工具结果；（2）保存在你本机 `~/.config/mmmux/` 的本地审计账本；（3）第三方云端标准 OAuth MCP 连接器经 HTTPS `/mcp` 网关接入时需在网关内存完成路由解析（零明文落盘，不同于端侧密文盲转发）；（4）路由层仍可见设备 ID、在线时间、字节量与延迟等基础元数据。

## 6. 默认沙箱模式 vs. 显式知情同意的完全访问模式

- **默认沙箱模式**：开箱即用默认开启。所有文件与命令工具均受授权工作区、`openat(O_DIRECTORY | O_NOFOLLOW)`、`SensitivePathGuard`、`env_clear()`、`/usr/bin/sandbox-exec` 与 Tier 3 逐次审批保护。
- **显式同意的完全访问模式**：可选无沙箱宿主模式，仅在用户于 Web 控制台明确同意风险披露并输入 `ENABLE FULL ACCESS`（或本地显式传入 `--full-access --i-accept-full-access-risk`）后才解除上述限制：
  > Attackers may attempt to steal your data or trick the model into taking unintended actions, including destroying data.
- **即时收回**：拉闸 Kill Switch、执行全部信任撤销或降级至 `free_starter` 时，云端立即清除 `full_host_access` 授权并向全部在线设备热推送降级 `EntitlementPushV2` 票据，毫秒级恢复沙箱保护。
