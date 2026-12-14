# 03. `hermes` 详细设计（校内节点守护进程）

## 1. 模块职责

`hermes` 部署在每台校内主机（如香橙派 1、香橙派 2 及后续更多节点）上，通过 `systemd` 开机自启。内部拆分为两个并发运行的子系统：

- **部分 A（`reporter/`，v0.1）**：自动探测本机校园网 DHCP IP → 对本地服务做健康检查 → 定时向 `atlas` 发送心跳；收到正常退出信号时主动发送 `deregister` 注销。
- **部分 B（`tunnel/`，v0.2）**：类 `frpc` 反向 TCP 转发客户端，主动向 `atlas` 建加密长连接，将本机 SSH `22` 等运维端口映射出去。

---

## 2. 目录与文件规划

```text
hermes/
├── Cargo.toml
├── README.md
├── hermes.example.toml        # 配置样例
└── src/
    ├── main.rs                # 入口：读配置、启日志、拉起 reporter 与（v0.2）tunnel、监听退出信号优雅注销
    ├── config.rs              # HermesConfig / ServiceConfig / TunnelConfig
    ├── network.rs             # 校园网网卡 IPv4 自动探测（兼容 DHCP 变动）
    ├── reporter/              # 部分 A：心跳、探活与主动注销（v0.1）
    │   ├── mod.rs
    │   ├── health.rs          # 本机服务 HTTP/TCP 探活
    │   └── heartbeat.rs       # 定时上报循环与退出注销
    └── tunnel/                # 部分 B：类 frpc 反向转发（v0.2 预留）
        └── mod.rs
```

---

## 3. 配置结构（`config.rs` & `hermes.example.toml`）

```rust
pub struct HermesConfig {
    /// 所属分组（可选，默认 "test"）
    pub group: String,
    /// 节点唯一名称，如 "orangepi-1"
    pub node_id: String,
    /// 云端 atlas 基础地址，如 "https://atlas.xjtu-launcher.cn"
    pub atlas_url: String,
    /// 请求头 `X-XJTU-Atlas-Secret` 对应的共享密钥
    pub atlas_secret: String,
    /// 心跳发送周期（秒），默认 15（应明显小于 atlas 的 ttl=45）
    pub heartbeat_interval: u64,
    /// 本地服务探活超时（毫秒），默认 1500
    pub health_check_timeout_ms: u64,
    /// 可选：显式指定校园网网卡名（如 "wlan0"）；不填则自动挑选
    pub campus_interface: Option<String>,
    /// 部分 A：需要向集群注册的本机服务
    pub services: Vec<ServiceConfig>,
    /// 部分 B（v0.2 预留）：需要反向转发到云端的运维 TCP 端口
    pub tunnels: Vec<TunnelConfig>,
}

pub struct ServiceConfig {
    pub name: String,
    pub protocol: Protocol,
    /// 必填：服务监听端口（校内直连端口；默认本机探活也连 127.0.0.1:{port}）
    pub port: u16,
    /// 可选：HTTP 探活 URL（如 "http://127.0.0.1:8080/health"）；未填时退化为 TCP 连通探活
    pub health_check: Option<String>,
}

pub struct TunnelConfig {
    pub name: String,
    pub local_addr: String,
    pub remote_port: u16,
}
```

核心方法：
- `HermesConfig::from_file(path: &Path) -> anyhow::Result<Self>`：加载并校验（`node_id`、`atlas_url`、`atlas_secret` 非空；`group` 缺省回落 `"test"`；`heartbeat_interval > 0`）。

---

## 4. 核心数据结构与方法签名

### 4.1 校园网 IP 自动探测（`network.rs`）

函数设计：
- `pub fn detect_campus_ip(preferred_interface: Option<&str>) -> anyhow::Result<IpAddr>`

探测优先级（避开 Docker 虚拟网桥与回环地址）：
1. 若指定了 `campus_interface`（如 `Some("wlan0")`）：在 `if_addrs::get_if_addrs()` 中取同名接口的非回环 IPv4。
2. 未指定时：过滤回环及常见虚拟网卡前缀（`lo`、`docker`、`br-`、`veth`、`virbr`、`utun`、`wg`、`tailscale`），在剩余 IPv4 中优先选 RFC1918 私网地址（特别是 `10.0.0.0/8`）。
3. 每次心跳前重新探测，校园网 DHCP 更换 IP 后自动刷新，无需重启 `hermes`。

### 4.2 本地服务探活（`reporter/health.rs`）

```rust
pub struct HealthChecker {
    client: reqwest::Client,
    timeout: Duration,
}
```

方法设计：
- `pub fn new(timeout: Duration) -> anyhow::Result<Self>`
- `pub async fn check(&self, service: &ServiceConfig) -> bool`
  - 若配置了 `service.health_check`：发 `GET` 请求，状态码 `2xx` 返回 `true`，否则 `false`；
  - 若未配置 `health_check`：执行 `tokio::time::timeout(self.timeout, TcpStream::connect(("127.0.0.1", service.port)))`，建连成功返回 `true`。

### 4.3 心跳上报与优雅注销（`reporter/heartbeat.rs`）

```rust
pub struct HeartbeatReporter {
    config: HermesConfig,
    client: reqwest::Client,
    checker: HealthChecker,
}
```

方法设计：
- `pub fn new(config: HermesConfig) -> anyhow::Result<Self>`
- `pub async fn report_once(&self) -> anyhow::Result<HeartbeatResponse>`
  1. 调用 `detect_campus_ip(...)` 获取当前校园网 IP；
  2. 对每个 `ServiceConfig` 调用 `self.checker.check(svc)` 构造 `Vec<LocalService>`（**即使服务探活失败，也照常上报 `healthy = false`**，这样 `/nodes` 能区分“机器活着、服务挂了”，同时 `/route` 不会把坏服务分给客户端）；
  3. 组装 `HeartbeatRequest`（带 `group`、当前 Unix 秒级时间戳），携带请求头 `proto::HEADER_ATLAS_SECRET` 向 `{atlas_url}{PATH_HEARTBEAT}` 发 `POST`。
- `pub async fn deregister(&self) -> anyhow::Result<()>`
  - 使用 **2 秒短超时** 携带 `proto::HEADER_ATLAS_SECRET` 向 `{atlas_url}{PATH_DEREGISTER}` 发送 `DeregisterRequest`，避免网络异常时卡住 `systemd` 关机流程。
- `pub async fn run_until_shutdown(&self)`
  - 启动后立刻上报一次，之后按 `heartbeat_interval` 循环执行 `report_once()`（单次失败只打 `warn!` 日志，不退出进程）；
  - 监听 `Ctrl-C` / `SIGTERM`，触发时退出循环并调用一次 `deregister()` 后干净退出。

---

## 5. v0.2 类 `frpc` 反向隧道预留设计（`tunnel/`，暂不实现）

二期在 `tunnel/mod.rs` 中补充：
- `TunnelClient`：与 `HeartbeatReporter` 并发运行，外层带指数退避重连循环（1s → 2s → 4s → 上限 30s）；
- 内部基于 `tokio-rustls` + `yamux` + `tokio::io::copy_bidirectional` 桥接云端端口到本地 `local_addr`，稳定后可替代香橙派现有的 `pi-tunnel.service`。
