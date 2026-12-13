# 04. `charon` 详细设计（统一传输内核 `charon-core` + 轻量应用 `charon-app`）

> **当前排期状态**：`charon` 暂缓编码实现，待西交 WebVPN 登录与访问链路完全验证跑通后再启动；先完成 `atlas` 与 `hermes` 的设计、编码与真机上线。

## 1. 核心定位与依赖关系（关键架构）

`charon` 是整个西交生态的**统一访问与传输底座**，拆分为 **`charon-core`** 和 **`charon-app`** 两部分。

**依赖方向（由下而上）**：`XJTU-Login-Core` 与 `charon-app` **共同依赖 `charon-core`**，而不是反向依赖：

```text
                    ┌──────────────────────────────────────────────┐
                    │           charon-core（底层核心库）            │
                    │  • 西交账号密码统一登录与会话管理               │
                    │  • 对接 atlas 路由查询 + 缓存与直连冷却         │
                    │  • 无痛自动访问（优先校内直连，不通自动转 WebVPN）│
                    │  • 同时单独暴露：纯直连接口 & 纯 WebVPN 接口    │
                    └──────────────────┬──────────────┬────────────┘
                                       │              │
                        ┌──────────────┘              └──────────────┐
                        ▼                                            ▼
          ┌──────────────────────────┐                ┌──────────────────────────┐
          │       charon-app         │                │     XJTU-Login-Core      │
          │  • 极轻量的独立端应用/服务 │                │  • 依赖 charon-core       │
          │  • 支持两种运行形态：      │                │  • 专注上层校园业务便利   │
          │    1) 无界面纯后台服务     │                │    服务（思源/教务/社区等）│
          │    2) 带轻量 GUI 客户端    │                └──────────────────────────┘
          │  • 远期承载本地分流 / TUN  │
          └──────────────────────────┘
```

---

## 2. 两部分职责划分

### 2.1 `charon-core`（底层核心库）
1. **统一身份登录与会话**：封装西交账号密码登录、Cookie / 会话持久化与自动续期，彻底收口认证与网络细节。
2. **三套访问接口并存**：
   - **自动模式（Auto，默认推荐）**：查 `atlas` 路由（支持 `group`，默认 `"test"`）→ 按 `RequestAdvice` 执行「短超时校内直连 → 全部候选失败触发 60 秒直连冷却 → 自动无痛切 WebVPN」；
   - **显式直连模式（Direct）**：单独暴露不走 WebVPN 的纯直连请求接口（适合已知必须在校内直连的场景）；
   - **显式 WebVPN 模式（WebVPN / Proxy）**：单独暴露强制走学校 WebVPN 的请求接口（自动完成 URL 改写与会话携带）。
3. **路由缓存与熔断冷却**：短期缓存 `atlas` 路由结果（默认 30s）与直连失败冷却状态（默认 60s），并提供 `invalidate_cache()` 给上层在网络切换时手动清空。

### 2.2 `charon-app`（轻量独立客户端 / 后台服务）
- 基于 `charon-core` 构建一个体积极小的独立程序，支持 **两种形态**：
  1. **无界面模式（Headless Service）**：直接作为本地后台服务启动（如提供本地代理 / 本地 HTTP 入口 / 远期 TUN 分流），不带图形界面；
  2. **带客户端界面模式（Lightweight GUI）**：套一层基于 **Slint** 的极轻量桌面 UI，方便登录西交账号、查看当前走直连还是 WebVPN、一键开关后台服务。
- 远期演进：在本机仅接管 `*.xjtu-launcher.cn` 等指定域名流量，系统级实现自动直连与 WebVPN 无感降级。

---

## 3. 未来目录规划（待启动 `charon` 阶段拆分为两个 crate 或子模块）

待 WebVPN 链路验证跑通、正式启动 `charon` 开发时，可按以下结构落地：

```text
charon/
├── README.md
├── charon-core/               # 底层库：登录 + atlas 路由 + 自动/直连/WebVPN 三套接口
│   ├── Cargo.toml
│   └── src/
│       ├── lib.rs
│       ├── auth.rs            # 西交账号密码登录与会话管理
│       ├── error.rs           # CharonError (thiserror)
│       ├── cache.rs           # 路由缓存与直连冷却 (RouterCache)
│       ├── router.rs          # 核心调度器 CharonRouter
│       └── transport/
│           ├── mod.rs         # CharonRequest / CharonResponse / RouteChannel
│           ├── direct.rs      # 显式直连执行器
│           └── webvpn.rs      # 显式 WebVPN 改写与执行器
└── charon-app/                # 独立轻量服务 + 可选轻量 GUI 客户端
    ├── Cargo.toml
    └── src/
        ├── main.rs            # 支持 --headless 纯服务模式与 GUI 模式
        ├── service.rs         # 本地常驻服务（代理 / 远期 TUN 分流）
        └── ui/                # 可选轻量桌面界面
```

---

## 4. `charon-core` 核心结构与接口草案（供后续启动时参考）

```rust
pub struct CharonConfig {
    pub atlas_url: String,
    pub group: String,                 // 默认 "test"
    pub direct_timeout: Duration,      // 默认 800ms
    pub route_cache_ttl: Duration,     // 默认 30s
    pub direct_fail_cooldown: Duration,// 默认 60s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteChannel {
    Direct,
    WebVpn,
}

pub struct CharonClient { ... }

impl CharonClient {
    /// 账号密码登录并建立校园/WebVPN 会话
    pub async fn login(&self, username: &str, password: &str) -> Result<(), CharonError>;

    /// 自动模式：查 atlas -> 优先校内直连 -> 失败自动无痛转 WebVPN
    pub async fn request_auto(&self, service_name: &str, req: CharonRequest) -> Result<CharonResponse, CharonError>;

    /// 显式直连模式（非 WebVPN）
    pub async fn request_direct(&self, url: &str, req: CharonRequest) -> Result<CharonResponse, CharonError>;

    /// 显式 WebVPN 模式
    pub async fn request_webvpn(&self, target_url: &str, req: CharonRequest) -> Result<CharonResponse, CharonError>;

    /// 手动清空路由缓存与直连冷却状态
    pub async fn invalidate_cache(&self);
}
```
