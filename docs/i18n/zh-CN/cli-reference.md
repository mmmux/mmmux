# CLI 参考

所有命令入口均按 [`brand.toml`](../../../brand.toml) 定义通过 `argv[0]` 解析自同一份二进制，采用 CalVer `YY.MDD.BUILD` 版本规范（`26.1228.2`）。

## 1. 日常命令（`mm` / `mmmux`）

- `mm status`：查看守护进程状态、CalVer 构建日期、`rtt=<n>ms`、`full_access`、Socket 路径与连接状态
- `mm ls`：列出已注册设备与授权工作区
- `mm login`：向已配置端点（`https://app.mmmux.com` 或自建 Worker）发起登录或配对

```bash
mm status
mm ls
mm login
```

## 2. 守护进程、完全访问与服务控制

- `mmmuxd serve`：运行后台守护进程（IPC + WSS + P2P + 8 秒 `hc` 状态跳变与清单采样）
- `mm doctor`：执行运行环境、`PATH` 与 Socket 诊断
- `mm service status`：检查服务归属与 LaunchAgent/systemd 状态
- **完全访问模式（`--full-access` / `MMMUX_FULL_ACCESS=1`）**：知情同意后显式开启，解除 `sandbox-exec`、`env_clear`、工作区限制与逐次审批；一旦租户 Kill Switch 触发将立即收回权限。

```bash
mmmuxd serve
mm doctor
mm service status
```

三个入口（`mm`、`mmmux`、`mmmuxd`）统一路由至 `26.1228.2` 运行时。
