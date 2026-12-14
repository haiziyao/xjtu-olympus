# 02. `atlas` 详细设计（云端注册与调度中心）

## 1. 模块职责与边界

`atlas` 运行在阿里云公网服务器（2C2G）上，定位极度纯粹——**只做节点注册、IP 同步与路由信息下发，不做网关/流量控制**（未来校内节点增多需要流控与负载均衡时，在校内部署独立 Gateway，仅将 Gateway 注册进 `atlas`）。

- **v0.1**：按 `(group, node_id)` 维护纯内存注册表（心跳续租 + `deregister` 主动注销 + `ttl` 自动摘除）、客户端来源 IP 识别与 `RequestAdvice` 判定、4 个 HTTP 接口；
- **v0.2**：类 `frps` 反向 TCP 隧道服务端，接收 `hermes` 连上来的加密多路复用连接，实现运维端口映射。

---

## 2. 目录与文件规划

```text
atlas/
├── Cargo.toml
├── README.md
├── atlas.example.toml         # 配置样例
└── src/
    ├── main.rs                # 启动入口：读配置、启日志、启 ttl 清理任务、绑定 Axum
    ├── config.rs              # AtlasConfig 加载、默认值与 CIDR 预解析校验
    ├── registry.rs            # ServiceRegistry 内存注册表、注销与过期摘除逻辑
    ├── client_ip.rs           # 客户端真实 IP 提取与交大网段分类器
    ├── http/                  # v0.1 HTTP 接口层
    │   ├── mod.rs             # AppState 与 Router 组装
    │   └── handlers.rs        # heartbeat / deregister / route / nodes 处理函数
    └── tunnel/                # v0.2 反向隧道接收端（预留目录）
        └── mod.rs
```

---

## 3. 配置结构（`config.rs` & `atlas.example.toml`）

```rust
pub struct AtlasConfig {
    /// 监听地址，部署在 Nginx 后建议监听 "127.0.0.1:9000"
    pub listen: String,
    /// 请求头 `X-XJTU-Atlas-Secret` 的期望密钥（非空）
    pub atlas_secret: String,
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

> 服务注册、注销及运维观测接口要求携带请求头 `proto::HEADER_ATLAS_SECRET`（`X-XJTU-Atlas-Secret`），既便于 Nginx 层提前过滤，也供 `atlas` 自身校验；节点按 Nacos 风格 `group`（默认 `"test"`）做逻辑分组隔离。

核心方法：
- `AtlasConfig::from_file(path: &Path) -> anyhow::Result<Self>`：读取 TOML 并做基本合法性检查（`!atlas_secret.trim().is_empty()`、`ttl > 0`、`evict_interval > 0`）。
- `AtlasConfig::parse_campus_nets(&self) -> anyhow::Result<Vec<IpNet>>`：启动时一次性把字符串 CIDR 解析为 `ipnet::IpNet`。

---

## 4. 核心数据结构与方法签名

### 4.1 内存注册表（`registry.rs`）

```rust
/// 注册表内保存的单个节点记录
pub struct NodeRecord {
    pub group: String,
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
    pub last_seen: Instant,
}

/// 线程安全的内存注册表（按 (group, node_id) 唯一索引，读多写少用 RwLock）
#[derive(Clone)]
pub struct ServiceRegistry {
    inner: Arc<RwLock<HashMap<(String, String), NodeRecord>>>,
    ttl: Duration,
}
```

方法设计：
- `pub fn new(ttl: Duration) -> Self`
- `pub async fn upsert_heartbeat(&self, req: HeartbeatRequest)`
  - 以 `(req.group, req.node_id)` 为 key 写入或覆盖 `NodeRecord`，把 `last_seen` 刷新为 `Instant::now()`。
- `pub async fn deregister(&self, group: &str, node_id: &str) -> bool`
  - 主动删除指定节点记录（`hermes` 正常退出时调用），返回是否实际移除了记录。
- `pub async fn healthy_instances(&self, group: &str, service_name: &str) -> Vec<ServiceInstance>`
  - 在指定 `group` 内遍历未过期节点（`last_seen.elapsed() <= self.ttl`），筛出 `svc.service_name == service_name && svc.healthy` 的条目，拼出 `ServiceInstance`；
  - 按 `node_id` 升序固定顺序返回（不做随机打散或负载均衡，由调用方决定如何使用）。
- `pub async fn list_nodes(&self, group: Option<&str>) -> Vec<NodeSummary>`
  - 返回未过期节点摘要；传入 `Some(g)` 时仅返回该组，传入 `None` 时返回全部分组，按 `(group, node_id)` 排序。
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
  - 命中任意交大出口 `IpNet` 返回 `RequestAdvice::Direct`，否则返回 `RequestAdvice::Proxy`。
- `pub fn extract_client_ip(headers: &HeaderMap, peer_addr: SocketAddr, trust_proxy_headers: bool) -> IpAddr`
  - `trust_proxy_headers == true` 时优先 `X-Real-IP`，其次 `X-Forwarded-For` 第一项，兜底 `peer_addr.ip()`；
  - `trust_proxy_headers == false` 时直接返回 `peer_addr.ip()`。

### 4.3 HTTP 接口层（`http/`）

```rust
#[derive(Clone)]
pub struct AppState {
    pub registry: ServiceRegistry,
    pub classifier: CampusClassifier,
    pub atlas_secret: Arc<str>,
    pub ttl: u64,
    pub trust_proxy_headers: bool,
}
```

路由与 Handler 契约（4 个接口）：

| 路由 | 方法 | 识别头 `X-XJTU-Atlas-Secret` | 输入 | 成功响应 | 说明 |
|---|---|---|---|---|---|
| `proto::PATH_HEARTBEAT` (`/api/v1/heartbeat`) | `POST` | **必验** | JSON `HeartbeatRequest`（`group` 可省略，默认 `"test"`） | `200` JSON `HeartbeatResponse` | 节点注册或续租 |
| `proto::PATH_DEREGISTER` (`/api/v1/deregister`) | `POST` | **必验** | JSON `DeregisterRequest`（`group` 默认 `"test"`） | `200` JSON `DeregisterResponse` | 节点正常退出时 0 秒主动摘除 |
| `proto::PATH_ROUTE` (`/api/v1/route`) | `GET` | 公开 | Query `?service=<name>&group=<opt>`（`group` 默认 `"test"`） | `200` JSON `RouteResponse` | 返回来源建议与按 `node_id` 排序的健康实例 |
| `proto::PATH_NODES` (`/api/v1/nodes`) | `GET` | **必验** | Query `?group=<opt>`（可选） | `200` JSON `NodesResponse` | 运维观测在线节点列表 |

关键函数：
- `http::build_router(state: AppState) -> Router`
- `http::handlers::handle_heartbeat(...)`
- `http::handlers::handle_deregister(...)`
- `http::handlers::handle_route(...)`
- `http::handlers::handle_nodes(...)`

> 注意：Axum 启动必须使用 `app.into_make_service_with_connect_info::<SocketAddr>()`，以便获取对端 TCP IP。

---

## 5. v0.2 反向隧道服务端预留设计（`tunnel/`，暂不实现）

二期将引入 `tokio-rustls` + `yamux`，在 `tunnel/mod.rs` 中预留：
- `TunnelServer`：监听独立隧道端口（如 `0.0.0.0:9443`），与 `hermes` 建立 `yamux::Connection`。
- `TunnelRegistry`：维护 `remote_port -> TunnelSession` 映射，按需将公网运维端口转发至对应校内节点。
