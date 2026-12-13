# 02. `atlas` 详细设计（云端注册与调度中心）

## 1. 模块职责

`atlas` 运行在阿里云公网服务器（2C2G）上，负责：
- **v0.1**：服务注册表（心跳续租 + TTL 自动清理）、客户端来源 IP 识别与 `RequestAdvice` 判定、HTTP 控制面接口；
- **v0.2**：类 `frps` 反向 TCP 隧道服务端，接收 `hermes` 连上来的加密多路复用连接，实现运维端口映射。

---

## 2. 目录与文件规划

```text
atlas/
├── Cargo.toml
├── README.md
├── atlas.example.toml         # 配置样例
└── src/
    ├── main.rs                # 启动入口：读配置、启日志、启 TTL 清理任务、绑定 Axum
    ├── config.rs              # AtlasConfig 加载、默认值与 CIDR 预解析校验
    ├── registry.rs            # ServiceRegistry 内存注册表与过期摘除逻辑
    ├── client_ip.rs           # 客户端真实 IP 提取与交大网段分类器
    ├── http/                  # v0.1 HTTP 接口层
    │   ├── mod.rs             # AppState 与 Router 组装
    │   ├── auth.rs            # Bearer Token 校验
    │   └── handlers.rs        # heartbeat / route / nodes 处理函数
    └── tunnel/                # v0.2 反向隧道接收端（预留目录）
        └── mod.rs
```

---

## 3. 配置结构（`config.rs` & `atlas.example.toml`）

```rust
pub struct AtlasConfig {
    /// 监听地址，部署在 Nginx 后建议监听 "127.0.0.1:9000"
    pub listen: String,
    /// 节点注册与管理接口共用的 Bearer Token
    pub token: String,
    /// 节点心跳租期（秒），默认 45
    pub ttl: u64,
    /// 后台清理过期节点的巡检间隔（秒），默认 10
    pub evict_interval: u64,
    /// 判定为“校内出口”的 CIDR 列表，如 ["202.117.0.0/16"]
    pub campus_cidrs: Vec<String>,
    /// 是否信任反向代理透传的 X-Real-IP / X-Forwarded-For
    pub trust_proxy_headers: bool,
}
```

核心方法：
- `AtlasConfig::from_file(path: &Path) -> anyhow::Result<Self>`：读取 TOML 并做基本合法性检查（`token` 非空、`ttl > 0`）。
- `AtlasConfig::parse_campus_nets(&self) -> anyhow::Result<Vec<IpNet>>`：启动时一次性把字符串 CIDR 解析为 `ipnet::IpNet`，避免每次请求重复解析。

---

## 4. 核心数据结构与方法签名

### 4.1 内存注册表（`registry.rs`）

```rust
/// 注册表内保存的单个节点记录
pub struct NodeRecord {
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
    pub last_seen: Instant,
}

/// 线程安全的内存注册表（读多写少，用 RwLock）
#[derive(Clone)]
pub struct ServiceRegistry {
    inner: Arc<RwLock<HashMap<String, NodeRecord>>>,
    ttl: Duration,
}
```

方法设计：
- `pub fn new(ttl: Duration) -> Self`
- `pub async fn upsert_heartbeat(&self, req: HeartbeatRequest)`
  - 以 `req.node_id` 为 key 写入或覆盖 `NodeRecord`，把 `last_seen` 刷新为 `Instant::now()`。
- `pub async fn healthy_instances(&self, service_name: &str) -> Vec<ServiceInstance>`
  - 遍历未过期节点（`last_seen.elapsed() <= self.ttl`），筛出 `svc.service_name == service_name && svc.healthy` 的条目，拼出 `ServiceInstance`；
  - 每次查询时也做实时 TTL 过滤，即使后台巡检还没跑到，也不会把已过期节点发给客户端。
- `pub async fn list_nodes(&self) -> Vec<NodeSummary>`
  - 返回所有未过期节点的摘要，按 `node_id` 排序，计算 `last_seen_secs_ago`。
- `pub async fn evict_expired(&self) -> usize`
  - 持写锁移除所有 `last_seen.elapsed() > self.ttl` 的节点，返回清理数量供日志记录。

### 4.2 客户端 IP 与校内判别（`client_ip.rs`）

```rust
#[derive(Clone)]
pub struct CampusClassifier {
    campus_nets: Arc<Vec<IpNet>>,
}
```

方法与函数设计：
- `pub fn new(campus_nets: Vec<IpNet>) -> Self`
- `pub fn advise(&self, client_ip: IpAddr) -> RequestAdvice`
  - 若 `client_ip` 命中任意 `IpNet`，返回 `RequestAdvice::Direct`；否则返回 `RequestAdvice::Proxy`。
- `pub fn extract_client_ip(headers: &HeaderMap, peer_addr: SocketAddr, trust_proxy_headers: bool) -> IpAddr`
  - 当 `trust_proxy_headers == true` 时：优先解析 `X-Real-IP`，其次取 `X-Forwarded-For` 第一个逗号前的 IP；均无效则退回 `peer_addr.ip()`。
  - 当 `trust_proxy_headers == false` 时：直接返回 `peer_addr.ip()`（防伪造）。

### 4.3 HTTP 接口层（`http/`）

```rust
#[derive(Clone)]
pub struct AppState {
    pub registry: ServiceRegistry,
    pub classifier: CampusClassifier,
    pub token: String,
    pub ttl: u64,
    pub trust_proxy_headers: bool,
}
```

路由与 Handler 契约：

| 路由 | 方法 | 鉴权 | 输入 | 成功响应 | 常见错误码 |
|---|---|---|---|---|---|
| `proto::PATH_HEARTBEAT` (`/api/v1/heartbeat`) | `POST` | Bearer Token | JSON `HeartbeatRequest` | `200` JSON `HeartbeatResponse` | `401` Token 无效、`400` JSON/字段非法 |
| `proto::PATH_ROUTE` (`/api/v1/route`) | `GET` | 公开 | Query `?service=<name>` | `200` JSON `RouteResponse` | `400` 缺少 `service` 参数 |
| `proto::PATH_NODES` (`/api/v1/nodes`) | `GET` | Bearer Token | 无 | `200` JSON `NodesResponse` | `401` Token 无效 |

关键函数：
- `http::build_router(state: AppState) -> Router`
- `http::auth::verify_bearer(headers: &HeaderMap, expected_token: &str) -> Result<(), StatusCode>`
- `http::handlers::handle_heartbeat(...)`
- `http::handlers::handle_route(...)`
- `http::handlers::handle_nodes(...)`

> 注意：Axum 启动必须使用 `app.into_make_service_with_connect_info::<SocketAddr>()`，否则 `ConnectInfo<SocketAddr>` 提取器会在运行期报错。

---

## 5. v0.2 反向隧道服务端预留设计（`tunnel/`，暂不实现）

二期将引入 `tokio-rustls` + `yamux`，在 `tunnel/mod.rs` 中预留：
- `TunnelServer`：监听独立隧道端口（如 `0.0.0.0:9443`），验证 `hermes` 节点身份后建立 `yamux::Connection`。
- `TunnelRegistry`：维护 `remote_port -> TunnelSession` 映射；当公网用户连接云端 `remote_port`（如 `2222`）时，在对应会话上 `open_stream()` 并用 `tokio::io::copy_bidirectional` 转发至校内节点。
