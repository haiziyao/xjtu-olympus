<p>
  <img src="../assets/icons/hermes.svg" width="72" alt="hermes icon" />
</p>

# hermes

> **赫尔墨斯（Hermes）** —— 众神信使兼边界穿越之神。  
> `hermes` 是运行在每台**校内硬件节点**（如香橙派及其他校内服务器）上的本地守护进程，通过一份配置文件 + `systemd` 自启动即可让新主机自动并入集群。

## 定位与双模块设计

为了实现“每扩展一台校内主机，只部署一个程序即可同时搞定业务入网与远程运维”，`hermes` 内部划分为 **两个核心部分**：

### 部分 A：服务注册与心跳上报模块（v0.1）
- **校园网 IP 自动探测**：自动识别本机校园网网卡（如 `wlan0`/`eth0`）当前通过 DHCP 拿到的内网 IP，无需手工固定物理网卡 IP；DHCP 换地址后下一次心跳自动刷新到云端 `atlas`。
- **本地服务健康检查**按配置逐个探测服务。失败的服务仍随心跳上报，标记为 `healthy = false`，其余服务继续探活。
- **定时心跳上报**使用 `X-XJTU-Atlas-Secret` 请求头鉴权，向 Atlas 上报分组、节点、当前校园网 IP 和服务列表。

### 部分 B：类 `frpc` 的 TCP 反向转发模块（v0.2）
- **运维端口穿透**：主动向云端 `atlas` 建立反向加密长连接，将本机指定 TCP 端口（如 SSH `22` 端口或特定调试端口）映射到云端暴露端口。
- **断线自动重连**：适配校园网偶发断流或 DHCP 租期刷新，支持指数退避重连与心跳保活。
- **替代手工隧道**：上线后可统一替代每台机器单独维护的 `pi-tunnel.service` 等手工 SSH 反向隧道脚本。

## 配置与启动

复制 [hermes.example.toml](./hermes.example.toml) 为 `hermes.toml`，按节点修改配置。默认读取当前目录下的 `hermes.toml`，也可用 `hermes -c /etc/xjtu-olympus/hermes.toml` 或 `--config` 指定路径。

- `atlas_url` 填写 HTTP 或 HTTPS 基础地址，可带路径前缀，不能含查询参数或片段。为防止转发密钥，心跳和注销请求不跟随重定向。收到 HTTP 401 时检查两端的 `atlas_secret` 是否一致。
- `group` 默认是 `test`。分组、节点和服务名会去除首尾空白并转为小写。同一节点内的服务名必须唯一。
- `heartbeat_interval` 默认 15 秒。启动后立即上报，单次心跳请求超时为 5 秒。上报失败后等待一个配置周期再试。
- `health_check_timeout_ms` 默认 1500 毫秒。配置 `health_check` 时，以 HTTP GET 返回 2xx 为健康。省略或留空时，检查 `127.0.0.1:{port}` 的 TCP 连通性。

## 部署形态

- 编译为对应架构（如 `aarch64-unknown-linux-gnu` / `x86_64`）的单文件二进制。
- 配套 `systemd` unit 文件实现开机自启与异常重启（`Restart=always`）。

## 当前状态

> ✅ **v0.0（部分 A）已实现并通过联调验收**：支持校园网 IPv4 自动探测（避开虚拟网卡与回环）、本地服务 HTTP/TCP 探活、带 `X-XJTU-Atlas-Secret` 的定时心跳上报，以及收到 `Ctrl-C`/`SIGTERM` 时 2 秒超时主动注销；部分 B（类 `frpc` 反向 TCP 转发）预留于 `src/tunnel/`。
