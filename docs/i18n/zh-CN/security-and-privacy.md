# 安全与隐私

无论由哪个 AI 模型或传输链路发起调用，`mmmux` 都在本地强制执行确定性安全边界。

## 1. 工作区与执行隔离

- **逐层 `openat` 防逃逸**：文件工具（`fs_list`、`fs_grep`、`fs_read`、`fs_write`、`fs_edit`）均使用 `O_DIRECTORY | O_NOFOLLOW` 与父目录 `(dev, ino)` 变更锁，阻断符号链接与 TOCTOU 越界。
- **沙箱化命令执行**：执行子进程前执行 `env_clear()` 清除环境变量、创建 `0700` 随机独立临时目录、启用 `process_group(0)` 进程组监管，并在 macOS 上通过 `/usr/bin/sandbox-exec` 限制单工作区写权限与敏感路径读取。

## 2. 3 级本地安全护栏与急停开关

- **Tier 1**：已授权工作区目录内的安全操作快速放行。
- **Tier 2**：绑定路径通配符、动作动词与有效期/次数预算的受限自动化规则。
- **Tier 3**：原生 `NSH` 置顶审批卡（`20s` `approval_hold_v2`、单次规范参数 `5` 分钟授权）以及由 `(daemon_instance_id, kill_switch_epoch)` 严格定序的一键 **Kill Switch**。

## 3. 凭据边界

网页端与浏览器扩展绝不持有长期本地工作站凭据。本地 IPC 套接字强制 `0600` 权限，远程中继连接强制使用 `wss://`。

## 4. Chrome 扩展权限披露

可选 Chrome MV3 扩展仅声明侧边栏控制中心、本地 Native IPC 回退与受控 WebChat 标签页路由所需的最小权限：

- `storage`：保存扩展配置、端点模式与本地会话状态。
- `scripting`：在受支持的 WebChat 源站上注入并协调内容脚本。
- `alarms`：在 MV3 Service Worker 中调度唤醒/重连与队列健康检查。
- `nativeMessaging`：通过本机 Native Messaging 宿主桥接工作站 `mmmuxd` 本地 IPC。
- `debugger`：仅对归属 mmmux 的受控页面附加固定集合的 DevTools 命令，不读取无关浏览历史。
- `sidePanel`：渲染 mmmux 侧边栏控制中心界面。

## 5. 托管云端中继 vs. DIY Cloudflare Worker 安全边界

| 对比维度 | 托管云端中继 (`app.mmmux.com`) | DIY Cloudflare Worker (`edge/cloudflare/`) |
| --- | --- | --- |
| **可见元数据** | 设备 ID、`conn_epoch`、流量与延迟计数、订阅档位、脱敏且 `<=280`B 的任务状态跳变摘要 | 仅在你自己的 Cloudflare 账号内留存最小路由元数据 |
| **永不留存** | 文件正文、代码 Diff、命令参数、提示词明文、原始终端输出 | 文件正文、代码 Diff、命令参数、提示词明文、原始终端输出 |
| **读写执行门禁** | 只读免费；写文件与沙箱执行需 Personal/Pro 权益票据 | 在 Cloudflare Workers Free 上全量读写执行免费（单租户自控） |
| **P2P 与托管推送** | 多区域中继、P2P UDP 信令、托管 SSE/WebSocket 推送与 Webhook 唤醒 | 仅单租户出站 WSS；不提供多区域托管 P2P 汇聚与托管推送服务 |

## 6. 默认沙箱模式 vs. 显式知情同意的完全访问模式

- **默认沙箱模式**：开箱即用默认开启。所有文件与命令工具均受授权工作区、`openat(O_DIRECTORY | O_NOFOLLOW)`、`SensitivePathGuard`、`env_clear()`、`/usr/bin/sandbox-exec` 与 Tier 3 逐次审批保护。
- **显式同意的完全访问模式**：可选无沙箱宿主模式，仅在用户于 Web 控制台明确同意风险披露并输入 `ENABLE FULL ACCESS`（或本地显式传入 `--full-access --i-accept-full-access-risk`）后才解除上述限制：
  > Attackers may attempt to steal your data or trick the model into taking unintended actions, including destroying data.
- **即时收回**：拉闸 Kill Switch、执行全部信任撤销或降级至 `free_starter` 时，云端立即清除 `full_host_access` 授权并向全部在线设备热推送降级 `EntitlementPushV2` 票据，毫秒级恢复沙箱保护。
