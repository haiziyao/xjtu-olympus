# Hermes · 校内节点上报

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

在每台运行服务的校内主机上启动一个 Hermes 进程。它识别校园网 IPv4，检查本机服务，再把地址和健康状态上报给 [Atlas](../atlas/README.md)。DHCP 地址变化后，下一次成功的心跳会更新目录。

## 注册第一项服务

在仓库根目录准备 [本机配置](hermes.example.toml)。

```sh
cp -n hermes/hermes.example.toml hermes/hermes.local.toml
chmod 600 hermes/hermes.local.toml
```

1. 将 `atlas_url` 指向节点可访问的 Atlas 基础地址。HTTP 和 HTTPS 都可用，跨主机优先 HTTPS。允许路径前缀，不能包含查询参数或片段。
2. 默认沿用 Proto 固定识别头。指定 `group` 与该组内唯一的 `node_id`。分组默认 `test`，分组、节点和服务名会去除首尾空白并转成小写。
3. 按实际监听情况编辑 `[[services]]`，删除不需要的模板条目。同一节点内服务名必须唯一。先确认本机健康检查通过，再确认服务绑定的地址可供校内客户端访问。

```sh
cargo run -p hermes -- --config hermes/hermes.local.toml
```

默认读取当前目录的 `hermes.toml`，也可用 `-c` 指定路径。启动后立即上报，在 Atlas 面板按分组和节点名核对结果。

## 验证服务是否可用

先在 Atlas 面板核对分组、节点地址和健康状态，再从另一台客户端查询路由。模板里的 `community-api` 属于 `test` 组，可以用 [Charon CLI](../charon/cli/README.md#查询一项已注册的服务) 查询。若只有本机能访问，检查业务进程是否只监听了 `127.0.0.1`。

[Charon 桌面端](../charon/runtime/README.md#哪些站点能接入) 固定查询 `prod` 组，浏览器接入还会校验服务名和地址。模板中的测试服务不会自动出现在桌面接入列表。

## 心跳和故障行为

| 环节 | 默认行为 |
|---|---|
| 健康检查 | `health_check_timeout_ms` 为 1500 毫秒。配置 `health_check` 时 HTTP GET 返回 2xx 才算健康。省略或留空时检查 `127.0.0.1:{port}` 的 TCP 连接 |
| 单项检查失败 | 该服务仍上报 `healthy = false`，其他服务继续探活 |
| 心跳 | `heartbeat_interval` 为 15 秒，单次请求超时 5 秒。失败后等待一个周期再试 |
| 请求头 | 心跳与注销默认使用 [Proto 识别头](../proto/README.md#请求速查)。遇到 401 核对服务端与上报端的识别值，遇到 3xx 核对最终地址。客户端不跟随重定向。 |
| 退出 | 收到 Ctrl+C 或 SIGTERM 时尝试在 2 秒内注销。意外断电后由 Atlas 租期机制清理 |

## 长期运行

在目标架构上运行 `cargo build --release -p hermes`，按 [systemd 模板](../deploy/systemd/hermes.service.example) 调整程序、配置路径和重启策略。执行 `cargo test -p hermes` 验证本地逻辑。反向 TCP 转发和断线重连仍属规划，现有运维隧道应独立保留。

[注册中心](../atlas/README.md) · [协议](../proto/README.md) · [工作区](../README.md)
