# 01. 需求规格与总体架构设计

## 1. 背景与核心诉求

`xjtu-olympus` 面向西安交通大学（XJTU）校园应用与社区生态，解决一个非常实际的资源与网络约束：

1. **云端成本极小化**：公网只部署 **1 台轻量云服务器**（如 2C2G，未来可按需升配至 4C8G），仅负责**统筹控制面**（节点注册、健康检查、来源判断与路由下发）以及极低流量的运维转发，不承载社区高带宽业务流量。
2. **充分利用校内硬件算力**：将手头多台校内硬件（香橙派及后续更多校内主机）纳入统一集群承载社区计算、存储与接口流量。
3. **内外网自动择优访问**：
   - **校内用户**：优先通过校园网内网直连校内节点，获得最低延迟与最高带宽；
   - **校外用户（或校内直连受限场景，如 AP 隔离 / aTrust）**：自动无感降级为经学校 WebVPN 访问同一校内节点；
4. **“配置即入网”的零心智扩展**：未来每新增一台校内硬件，只需部署一个程序 + 一份配置文件 + `systemd` 开机自启，即可自动注册业务服务并（二期）接入运维转发，无需手工维护多套隧道与 IP 映射。

---

## 2. 需求清单与版本边界

### 2.1 功能性需求

| 编号 | 所属组件 | 需求描述 | 目标版本 |
|---|---|---|---|
| FR-01 | `proto` | 定义三端共享的强类型协议结构体、枚举与路径常量 | v0.1（已完成） |
| FR-02 | `atlas` | 接收校内节点心跳与主动注销，按 `(group, node_id)` 维护内存注册表（默认 `group = "test"`），支持 `ttl` 超时自动摘除 | v0.1 |
| FR-03 | `atlas` | 提供路由查询接口，结合客户端来源 IP 给出 `Direct` / `Proxy` 建议并按固定顺序返回健康实例列表 | v0.1 |
| FR-04 | `atlas` | 提供集群节点状态查询接口（支持按 `group` 过滤），方便运维排错 | v0.1 |
| FR-05 | `hermes` | 自动探测本机校园网网卡当前 DHCP IPv4（不强改物理网卡为静态 IP） | v0.1 |
| FR-06 | `hermes` | 定期对本机声明的服务做健康探活，并按周期向 `atlas` 上报心跳 | v0.1 |
| FR-07 | `charon` | `charon-core` 封装西交账号密码登录、查 `atlas` 路由、无痛自动直连/WebVPN 降级，并单独暴露显式直连与显式 WebVPN 接口（待 WebVPN 链路跑通后启动） | v0.3 |
| FR-08 | `charon` | `charon-app` 基于 `charon-core` 提供极轻量独立程序，支持「无界面后台服务」与「带轻量 GUI 客户端」两种运行形态 | v0.3+ |
| FR-09 | `atlas` + `hermes` | 内置类 `frps` / `frpc` 反向 TCP 转发模块（基于 TLS + 多路复用），支持校外 SSH 22 等运维端口访问，替代手工 `pi-tunnel.service` | v0.2 |
| FR-10 | `deploy` | 提供标准 `systemd` 服务模板与配置样例，支持一键部署自启 | v0.2 |
| FR-11 | `charon` | `XJTU-Login-Core` 改为依赖 `charon-core`，在其之上封装各类校园业务便利服务（思源/教务/社区等） | v0.3 |
| FR-12 | `charon` | 远期探索：`charon-app` 扩展本地 TUN / 分流代理模式，登录后系统级仅接管 `*.xjtu-launcher.cn` 流量 | v1.x（暂不做） |

### 2.2 明确的非目标（Non-Goals）

- **不修改校内物理网卡为静态 IP**：校园无线网（如 `XJTU_STU`）由学校 DHCP 统一管理（含租期回收与二层安全校验），`hermes` 始终顺应 DHCP 并通过心跳自动刷新最新 IP。
- **不通过学校 WebVPN 承载 SSH（22 端口）运维**：WebVPN 是 L7 HTTP/HTTPS 反向代理，不支持原生 L4 TCP 22；运维层与业务层彻底解耦，走独立反向 TCP 隧道。
- **v0.1 不引入数据库 / Redis**：`atlas` 注册表全部存内存，靠节点定时心跳自愈，重启后 15 秒内自动重建全量状态。
- **`atlas` 不承担网关/负载均衡职责**：`atlas` 只负责 IP 同步与服务注册发现，按 `node_id` 固定顺序返回健康实例；未来校内节点增多需要流控与负载均衡时，在校内部署独立 Gateway 并只把 Gateway 注册到 `atlas`。
- **v0.1 不做强制 Token 鉴权**：改用 Nacos 风格的 `group` 分组机制（默认 `"test"`）实现环境隔离与内部约定；如后续公网暴露需要，再增量补可选 Token 校验。
- **`charon` 暂缓实现，且作为最底层依赖**：待 WebVPN 登录访问链路验证跑通后再开发 `charon`；架构上由 `charon-core` 封装统一登录与直连/WebVPN 访问能力，上层的 `XJTU-Login-Core` 与 `charon-app` 共同依赖 `charon-core`。
- **不负责多校内节点之间的数据同步**：当多台校内主机跑无状态业务 API 时，建议共用同一主库，避免数据分叉（不在本中间件职责内）。

---

## 3. 核心领域模型（四个基本概念）

为避免概念混淆，全仓库严格统一以下四个术语（对齐 Nacos 语义）：

| 术语 | 含义 | 举例 |
|---|---|---|
| **Node（节点）** | 一台物理或虚拟主机，拥有唯一 `node_id` 与一个当前校园网 IP | `orangepi-1`（`10.69.254.9`） |
| **Service（服务）** | 一类业务的逻辑名（抽象概念），消费端只按服务名寻址 | `"community-api"`、`"image-cdn"` |
| **Instance（实例）** | 某个 Service 在某台 Node 上运行的一个具体副本 | `orangepi-1` 上的 `http://10.69.254.9:8080` |
| **Protocol（请求协议）** | 实例对外提供访问的应用层协议 | `http` / `https` |

数据视角转换：
- **`hermes` 上报视角（按 Node）**：我是 `orangepi-1`，当前校园网 IP 为 `10.69.254.9`，本机跑着 2 个 `LocalService`。
- **`atlas` 聚合视角（按 Service）**：将所有活跃节点的数据按 `service_name` 聚合，对外输出 `Vec<ServiceInstance>`。
- **`charon` 消费视角（按 Service）**：只问 `"community-api"` 现在有哪些健康实例，以及云端建议 `Direct` 还是 `Proxy`。

---

## 4. 总体分层架构

```text
                       [客户端：charon（SDK / CLI → 集成 XJTU-Login-Core）]
                                              │
                 ┌────────────────────────────┴────────────────────────────┐
                 │ ① GET /api/v1/route?service=community-api               │
                 ▼                                                         │
┌─────────────────────────────────────────┐                                │
│            atlas（阿里云 2C2G）           │                                │
│  [http 层]   注册 / 路由查询 / 节点观测    │                                │
│  [registry] 内存注册表 + TTL 自动摘除     │                                │
│  [client_ip]真实 IP 提取 + 交大 CIDR 判别 │                                │
│  [tunnel]   (v0.2) 类 frps 反向 TCP 接收  │                                │
└───────────────────┬─────────────────────┘                                │
                    │                                                      │
     POST /api/v1/heartbeat (v0.1)                                         │
     TLS + yamux 反向隧道 (v0.2)                                            │
        ┌───────────┴───────────┐                                          │
        ▼                       ▼                                          ▼
[hermes @ orangepi-1]    [hermes @ node-2]                 ② 业务请求执行状态机：
• network: 读 wlan0 IP   • systemd 开机自启                  • Direct：短超时直连校内实例
• reporter: 探活+心跳     • 一份 hermes.toml                 • 失败/冷却/Proxy：降级走 WebVPN
• tunnel: (v0.2) 转发22                                      • 缓存路由与直连可用状态
```

---

## 5. 仓库目录规划

```text
xjtu-olympus/
├── Cargo.toml                        # Workspace 根配置与统一依赖版本
├── README.md                         # 项目总览
├── docs/                             # 架构与详细设计文档
│   ├── 01-requirements-and-architecture.md
│   ├── 02-atlas-design.md
│   ├── 03-hermes-design.md
│   └── 04-charon-design.md
├── deploy/                           # 运维部署模板
│   └── systemd/
│       ├── atlas.service.example
│       └── hermes.service.example
├── proto/                            # 三端共享协议库（已完成 v0.1）
├── atlas/                            # 云端注册与调度中心（含 atlas.example.toml）
├── hermes/                           # 校内节点守护进程（含 hermes.example.toml）
└── charon/                           # 客户端消费与智能路由模块
```

---

## 6. 关键工程约束与安全设计

1. **全线纯 Rust TLS（`rustls`）**：避免 OpenSSL 动态库依赖，保障 macOS / x86_64 Linux / ARM64 香橙派（openEuler 22.03）一致编译。
2. **依赖与 `XJTU-Login-Core` 对齐**：统一 Rust Edition 2024、`tokio 1`、`reqwest 0.12`、`serde 1`、`thiserror 2`、`url 2`。
3. **分组隔离与防伪造**：
   - 使用 `group`（默认 `"test"`）区分测试/正式环境与不同项目组；
   - 仅在配置 `trust_proxy_headers = true`（且确认 `atlas` 只监听 `127.0.0.1` 由本机 Nginx 反代）时才读取 `X-Real-IP` / `X-Forwarded-For`，防止公网伪造请求头绕过来源判断。
4. **优雅降级与自愈**：
   - `hermes` 网络抖动发心跳失败绝不退出进程，持续按周期重试；
   - `charon` 直连超时后短期熔断冷却，避免连续请求重复卡顿，同时提供手动清空缓存接口应对网络环境切换。
