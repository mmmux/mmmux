# CLI 参考

所有命令入口均按 [`brand.toml`](../../../brand.toml) 定义通过 `argv[0]` 解析自同一份二进制，采用 CalVer `YY.MDD.BUILD` 版本规范（`26.1228.33`）。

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

- `mmmuxd serve`：运行后台守护进程（IPC + WSS + P2P + 状态跳变与清单采样）
- `mm doctor`：执行运行环境、`PATH` 与 Socket 诊断
- `mm service status`：检查服务归属与 LaunchAgent/systemd 状态
- **完全访问模式（`--full-access` / `MMMUX_FULL_ACCESS=1`）**：知情同意后显式开启，解除 `sandbox-exec`、`env_clear`、工作区限制与逐次审批；一旦租户 Kill Switch 触发将立即收回权限。

```bash
mmmuxd serve
mm doctor
mm service status
```

三个入口（`mm`、`mmmux`、`mmmuxd`）统一路由至 `26.1228.33` 运行时。

## 3. 多内核与零复用器兜底命令树（M1 / M2 规范目标）

总架构师已签收的 M1/M2 规范（[`docs/architecture/multi-kernel-nsh-workbench.md`](../../../docs/architecture/multi-kernel-nsh-workbench.md)）定义了 6 棵兜底子命令树，即使本机**零外部复用器**（`hc`、`rex`、`tmux` 均未安装）也可完整运行：

| 命令树 | 子命令与职责 |
| --- | --- |
| `1. mm doctor` | `mm doctor [--json] [--fix]` —— 检查 `mmmuxd.sock`、内核（`hc`/`rex`/`tmux`/`mm_native`）、Agent CLI、`openat` 沙箱、扩展桥接与中继连通性 |
| `2. mm runtime` | `check`、`install <hc\|rex\|tmux>`、`upgrade <hc\|rex\|tmux\|all>`、`adopt <hc-machine>`（引导 `bridged_via_hc` → `direct_enrolled`）；伴生命令：`mm upgrade` 与 `mm wake-hook <list\|add\|remove\|test>` |
| `3. mm exec` | `mm exec [--workspace <dir>] [--timeout <sec>] [--json] -- <cmd> [args...]` —— 经 `mmmuxd` 同步沙箱执行 |
| `4. mm command` | `start`、`list [--active\|--all]`、`read <exec_id> [--offset <n>] [--tail <lines>] [--follow]`、`kill <exec_id> [--signal <sig>]` —— 对接 `mmmux_exec_*` 与 SQLite 账本 |
| `5. mm skill` | `list`、`load <name> [--raw]`、`install <name\|path\|url>`、`sync [--target <codex\|agy\|claude\|opencode\|pi\|all>]` |
| `6. Session orchestration` | 跨 `hc` / `rex` / `tmux` / `mm_native` 无差别编排：`ls [--state needs-input]`、`spawn [--kernel auto]`、`send [--queue]`、`wait [--until done\|blocked\|any]`、`attach [--write\|--read-only]`、`stop [--force]`、`graph [--format tree\|json\|dot]` |
