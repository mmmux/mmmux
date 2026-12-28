# 目录结构与排障

查看独立 `mmmux`（`26.1228.2`，CalVer `YY.MDD.BUILD`）配置目录结构、运行诊断以及安全管理后台服务。

## 1. 独立配置目录结构

首次运行时，`mm` 与 `mmmuxd` 会初始化 `~/.config/mmmux/`（`0700` 状态与配置目录及 `0600` 权限的 `mmmuxd.sock` IPC Socket）。所有本地护栏策略、设备身份、`events.db` SQLite WAL 账本与运行时凭据均收敛在 `~/.config/mmmux/` 内。

## 2. 诊断与回滚

```bash
mm status
mm doctor
mm service status
mm service rollback
```

- 在无外挂宿主后端的无头 `mmmuxd serve` 模式下，`dispatch_agent` 会按安全设计以 `backend_unavailable` fail-closed 拒止（`hc` 适配器已兼容 `hc ls --json` 与 `hc get --json` 对象型 `status`）。
- 若已开启完全访问模式且需紧急锁死，在控制台或托盘触发租户 Kill Switch 即可立即收回全机执行权限。
