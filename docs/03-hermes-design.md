# Hermes 节点上报

每台校内主机运行一个 Hermes 进程。它在每轮上报时读取当前 IP、检查本机服务，再将结果发送给 Atlas。启动和部署方式见 [Hermes](../hermes/README.md)，字段示例见 [配置模板](../hermes/hermes.example.toml)。

## 节点身份与地址

`group` 和 `node_id` 共同标识一个节点。同组的不同设备要用不同的节点名，否则两台主机会轮流覆盖同一份记录。DHCP 重新分配地址时保持节点名不变。

[地址选择](../hermes/src/network.rs) 有两条路径。

- 指定 `campus_interface` 时，只选择该网卡上的可用 IPv4 地址。找不到合适地址时，本轮上报失败。
- 自动选择时，排除回环、链路本地地址与常见虚拟接口，优先选择 `10.0.0.0/8`，随后尝试其他私网 IPv4，最后选择剩余的可用 IPv4。

多网卡设备应核对 Atlas 收到的地址。Charon 桌面运行时只接入符合其站点和地址范围的实例。

## 一轮心跳

1. [配置加载](../hermes/src/config.rs) 读取 Atlas 地址、固定识别头和 `services` 列表。
2. [健康检查](../hermes/src/reporter/health.rs) 对配置了 `health_check` 的服务发送 HTTP GET，以 2xx 为成功。其他服务检查 `127.0.0.1` 上对应端口的 TCP 连接。超时由 `health_check_timeout_ms` 控制。
3. [上报任务](../hermes/src/reporter/heartbeat.rs) 将节点地址与各项服务的健康状态放进同一个请求，Atlas 返回确认结果与租期。单项服务探活失败时，其他健康服务仍可被查询。

配置模板的心跳间隔为 15 秒，Atlas 的示例租期为 45 秒。探活按服务逐项执行，服务数量和超时都会影响上报耗时。排查节点反复过期时，应同时核对探活耗时、网络延迟与心跳间隔。

## 退出与失联

正常退出时，Hermes 尝试主动注销。断电或网络中断时，Atlas 在租期结束后停止返回这个节点的实例。接口约定见 [Proto](../proto/README.md)，租期与缓存见 [Atlas 注册中心](02-atlas-design.md)。

## 反向隧道设计草案

反向 TCP 隧道尚未实现。

二期在 `tunnel/mod.rs` 中补充：
- `TunnelClient`：与 `HeartbeatReporter` 并发运行，外层带指数退避重连循环（1s → 2s → 4s → 上限 30s）；
- 内部基于 `tokio-rustls` + `yamux` + `tokio::io::copy_bidirectional` 桥接云端端口到本地 `local_addr`，稳定后可替代香橙派现有的 `pi-tunnel.service`。
