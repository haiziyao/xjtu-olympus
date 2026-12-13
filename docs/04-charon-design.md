# 04. `charon` 详细设计（客户端消费与智能路由）

## 1. 模块职责与演进定位

`charon` 同时提供 **库接口（`lib.rs`）** 与 **独立 CLI Demo（`main.rs`）**：

- **v0.1（独立验证）**：向 `atlas` 查询目标服务路由（支持 `group`，默认 `"test"`），执行「短超时校内直连 → 失败自动降级 WebVPN」核心状态机；先使用轻量占位/可配置 `WebVpnAdapter` 验证链路，不依赖尚未重构完成的 `XJTU-Login-Core`。
- **v0.3（生态集成）**：待 `XJTU-Login-Core` 重构并跑通后，通过 `WebVpnAdapter` trait 正式集成，复用其统一身份认证与 WebVPN 会话。
- **v1.x（远期畅想）**：在 `tun/` 模块扩展本地分流代理或虚拟网卡模式，登录后系统级仅接管 `*.xjtu-launcher.cn` 流量。

---

## 2. 目录与文件规划

```text
charon/
├── Cargo.toml
├── README.md
└── src/
    ├── lib.rs                 # 库导出入口（供 XJTU-Login-Core 直接依赖）
    ├── main.rs                # 独立 CLI Demo 入口（方便脱离 Launcher 单独联调）
    ├── error.rs               # CharonError 错误枚举（thiserror）
    ├── cache.rs               # 路由结果缓存 + 直连熔断冷却状态
    ├── router.rs              # 核心调度器 CharonRouter 与直连/降级状态机
    ├── transport/             # 传输层抽象
    │   ├── mod.rs             # CharonRequest / CharonResponse / trait WebVpnAdapter
    │   ├── direct.rs          # 短超时校内直连执行器
    │   └── proxy.rs           # Demo 阶段的 WebVPN 占位/配置适配器
    └── tun/                   # v1.x 本地分流 / TUN 模式（远期预留目录）
        └── mod.rs
```

---

## 3. 核心数据结构、Trait 与方法签名

### 3.1 错误类型（`error.rs`）

```rust
#[derive(Debug, thiserror::Error)]
pub enum CharonError {
    #[error("failed to query atlas route: {0}")]
    AtlasUnreachable(String),

    #[error("no healthy instance available for service '{0}'")]
    NoHealthyInstance(String),

    #[error("direct request failed: {0}")]
    DirectFailed(String),

    #[error("proxy (WebVPN) request failed: {0}")]
    ProxyFailed(String),

    #[error("invalid url: {0}")]
    InvalidUrl(String),
}
```

### 3.2 传输层抽象（`transport/mod.rs`）

保持请求/响应结构极简，既方便独立 Demo 测试，也容易在 `XJTU-Login-Core` 里做薄封装：

```rust
pub struct CharonRequest {
    pub method: reqwest::Method,
    /// 相对路径与查询串，例如 "/health" 或 "/api/me?foo=1"
    pub path: String,
    pub headers: reqwest::header::HeaderMap,
    pub body: Option<Vec<u8>>,
}

pub struct CharonResponse {
    pub status: reqwest::StatusCode,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
    /// 记录本次实际命中的通道，便于日志观测与排错
    pub via: RouteChannel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteChannel {
    Direct,
    Proxy,
}

/// WebVPN 降级适配器：由上层（Demo 或 XJTU-Login-Core）注入具体实现
pub trait WebVpnAdapter: Send + Sync {
    fn send_via_webvpn(
        &self,
        target_url: &str,
        req: &CharonRequest,
    ) -> impl std::future::Future<Output = Result<CharonResponse, CharonError>> + Send;
}
```

> **为什么用 trait 解耦？**  
> `XJTU-Login-Core` 已经内置了交大 WebVPN 的 AES URL 加密和 `reqwest_cookie_store` 会话管理。通过 `WebVpnAdapter`，`charon` 自身无需反向依赖 `XJTU-Login-Core`，保持轻量且可单独做单元测试；集成时只需在 `XJTU-Login-Core` 里为 `ContextLogin` 实现这一个方法即可。

### 3.3 缓存与熔断冷却（`cache.rs`）

```rust
pub struct RouteCacheEntry {
    pub route: RouteResponse,
    pub fetched_at: Instant,
}

pub struct RouterCache {
    routes: RwLock<HashMap<String, RouteCacheEntry>>,
    /// 若直连最近失败过，在冷却期结束前跳过直连试探，避免每个请求重复卡顿
    direct_blocked_until: RwLock<Option<Instant>>,
    route_ttl: Duration,
    direct_cooldown: Duration,
}
```

方法设计：
- `pub async fn get_route(&self, service_name: &str) -> Option<RouteResponse>`
- `pub async fn put_route(&self, service_name: String, route: RouteResponse)`
- `pub async fn is_direct_in_cooldown(&self) -> bool`
- `pub async fn mark_direct_failed(&self)`
- `pub async fn clear(&self)`（网络切换时调用，例如电脑回到宿舍连上校园网后立刻清空冷却状态）

### 3.4 核心路由器（`router.rs`）

```rust
pub struct CharonConfig {
    /// 云端 atlas 地址，如 "https://atlas.xjtu-launcher.cn"
    pub atlas_url: String,
    /// 默认查询分组，默认 "test"
    pub group: String,
    /// 校内直连短超时，默认 800ms
    pub direct_timeout: Duration,
    /// 路由结果缓存时长，默认 30s
    pub route_cache_ttl: Duration,
    /// 直连失败后的冷却时长，默认 60s
    pub direct_fail_cooldown: Duration,
}

pub struct CharonRouter<A: WebVpnAdapter> {
    config: CharonConfig,
    atlas_client: reqwest::Client,
    direct_client: reqwest::Client,
    adapter: A,
    cache: RouterCache,
}
```

核心方法：
- `pub fn new(config: CharonConfig, adapter: A) -> Result<Self, CharonError>`
- `pub async fn fetch_route(&self, service_name: &str) -> Result<RouteResponse, CharonError>`
  - 先查缓存，未命中则向 `{atlas_url}{PATH_ROUTE}?group={group}&service={service_name}` 拉取并写入缓存。
- `pub async fn request(&self, service_name: &str, req: CharonRequest) -> Result<CharonResponse, CharonError>`
  - **状态机流程**：
    1. `fetch_route(service_name)` 拿到 `RouteResponse`；若 `instances` 为空，返回 `NoHealthyInstance`。
    2. 判断是否尝试直连：`route.request_advice == RequestAdvice::Direct && !cache.is_direct_in_cooldown()`：
       - **是**：按 `instances` 列表顺序依次用 `direct_client`（800ms 短超时）尝试直连；任意实例成功则立刻返回 `via: RouteChannel::Direct`；**仅当所有候选实例直连均失败时**，才调用 `cache.mark_direct_failed()` 进入 60 秒冷却并无缝落入步骤 3。
       - **否**：直接进入步骤 3（0 等待）。
    3. 取首个实例拼出 `target_url`，调用 `self.adapter.send_via_webvpn(&target_url, &req)`，返回 `via: RouteChannel::Proxy`。
- `pub async fn invalidate_cache(&self)`

---

## 4. 独立 CLI Demo 形态（`main.rs`）

v0.1 的 `charon` 命令行工具用于快速演示和端到端联调，例如：
```bash
# 请求名为 community-api 的服务下的 /health 接口，打印实际走的是 Direct 还是 Proxy、耗时与返回体
cargo run -p charon -- \
  --atlas-url http://127.0.0.1:9000 \
  --service community-api \
  --path /health
```
Demo 阶段可提供一个极简 `MockOrCookieWebVpnAdapter`，方便你在未集成 `XJTU-Login-Core` 前直接验证「直连成功」与「直连超时自动降级」两条分支。

---

## 5. v1.x 本地分流 / TUN 远期预留（`tun/`，暂不实现）

远期如需实现“本地启动后仅接管 `*.xjtu-launcher.cn` 流量并自动直连/降级”：
- 优先评估轻量方案：**本地 HTTP/SOCKS5 代理 + 域名分流规则（PAC / 系统代理）**，直接复用 `CharonRouter`；
- 如需真正无感拦截所有非代理感知程序，再基于现成 TUN/代理工具或 `tun-rs` 接入 `CharonRouter`。
