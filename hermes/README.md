<p>
  <img src="../assets/icons/hermes.svg" width="72" alt="hermes icon" />
</p>

# hermes

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

> **赫尔墨斯（Hermes）** —— 众神信使兼边界穿越之神。  
> `hermes` 是运行在每台**校内硬件节点**（如香橙派及其他校内服务器）上的本地守护进程，通过一份配置文件 + `systemd` 自启动即可让新主机自动并入集群。

## 定位与双模块设计

为了实现“每扩展一台校内主机，只部署一个程序即可同时搞定业务入网与远程运维”，`hermes` 内部划分为 **两个核心部分**：

### 部分 A：服务注册与心跳上报模块（v0.1）
- **校园网 IP 自动探测**：自动识别本机校园网网卡（如 `wlan0`/`eth0`）当前通过 DHCP 拿到的内网 IP，无需手工固定物理网卡 IP；DHCP 换地址后下一次心跳自动刷新到云端 `atlas`。
- **本地服务健康检查**：按配置定期探测本机声明的服务端口（如 `127.0.0.1:8080`），服务异常时停止上报健康状态，避免客户端请求落到故障节点。
- **定时心跳上报**：携带 `node_id`、服务列表、最新校园网 `IP:Port` 与鉴权 Token，定时向云端 `atlas` 注册与续租。

### 部分 B：类 `frpc` 的 TCP 反向转发模块（v0.2）
- **运维端口穿透**：主动向云端 `atlas` 建立反向加密长连接，将本机指定 TCP 端口（如 SSH `22` 端口或特定调试端口）映射到云端暴露端口。
- **断线自动重连**：适配校园网偶发断流或 DHCP 租期刷新，支持指数退避重连与心跳保活。
- **替代手工隧道**：上线后可统一替代每台机器单独维护的 `pi-tunnel.service` 等手工 SSH 反向隧道脚本。

## 预期配置示例（`hermes.toml` 草案）

```toml
node_id = "orangepi-1"
atlas_url = "https://atlas.xjtu-launcher.cn"
token = "your-cluster-token"
heartbeat_interval_secs = 15

# 可选：指定用于探测校园网 IP 的网卡（不填则自动推断默认出口网卡）
campus_interface = "wlan0"

# 部分 A：注册给校内直连 / WebVPN 访问的业务服务
[[services]]
name = "community-api"
local_addr = "127.0.0.1:8080"
campus_port = 8080
health_check = "http://127.0.0.1:8080/health"

# 部分 B（v0.2）：经云端反向转发的运维 TCP 端口
[[tunnels]]
name = "ssh"
local_addr = "127.0.0.1:22"
remote_port = 2222
```

## 部署形态

- 编译为对应架构（如 `aarch64-unknown-linux-gnu` / `x86_64`）的单文件二进制。
- 配套 `systemd` unit 文件实现开机自启与异常重启（`Restart=always`）。

## 当前状态

> ✅ **v0.0（部分 A）已实现并通过联调验收**：支持校园网 IPv4 自动探测（避开虚拟网卡与回环）、本地服务 HTTP/TCP 探活、带 `X-XJTU-Atlas-Secret` 的定时心跳上报，以及收到 `Ctrl-C`/`SIGTERM` 时 2 秒超时主动注销；部分 B（类 `frpc` 反向 TCP 转发）预留于 `src/tunnel/`。
