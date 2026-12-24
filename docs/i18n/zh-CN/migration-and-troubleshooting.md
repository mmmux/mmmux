# 配置布局与排障

查看独立的 `mmmux` `2.0` 本地配置布局、运行诊断并管理守护进程服务。

## 1. 独立配置目录布局

首次运行时，`mm` 与 `mmmuxd` 会自动初始化 `~/.config/mmmux/`（`0700` 权限状态/配置目录与 `0600` 权限 `mmmuxd.sock` IPC 套接字）。所有本地护栏策略、设备身份与运行时凭据均严格隔离在 `~/.config/mmmux/` 目录内。

## 2. 诊断与回滚

```bash
mm status
mm doctor
mm service status
mm service rollback
```

如果在纯无头 `mmmuxd serve` 模式下未挂载本地 Agent 宿主，`dispatch_agent` 会按设计 fail-closed 返回 `backend_unavailable`。
