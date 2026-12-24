# CLI 参考

所有命令入口均由同一原生二进制根据 `argv[0]` 分发，标识符由 [`brand.toml`](../../../brand.toml) 统一定义。

## 1. 日常命令（`mm` / `mmmux`）

- `mm status`：查看守护进程、套接字与连接状态
- `mm ls`：列出已接入设备与工作区
- `mm login`：登录或配对到已配置的入口

```bash
mm status
mm ls
mm login
```

## 2. 守护进程与兼容入口

- `mmmuxd serve`：启动后台守护进程（IPC + WSS + P2P）
- `mm doctor`：运行环境与迁移诊断
- `mm service status`：查看服务归属与状态

```bash
mmmuxd serve
mm doctor
mm service status
```

`mm`、`mmmux`、`mmmuxd` 三个入口均直接路由至统一 v2.0 运行时。
