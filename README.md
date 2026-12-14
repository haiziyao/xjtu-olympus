# xjtu-olympus

面向西安交通大学（XJTU）校园生态的自研基础设施与网络中间件集合（Rust Workspace）。

## 项目愿景

随着社区与校园应用的发展，核心诉求是用**极低成本的云端统筹节点**（例如单台 2C2G 云服务器）统一调度分布在校内的多台自有硬件节点（如香橙派及更多校内主机）：

- **云端只做大脑（Control Plane）**：负责节点注册、心跳健康检查、来源网络判断与路由分发，以及按需承载少量运维/兜底隧道流量。
- **校内硬件承载业务（Campus Edge）**：社区计算与数据流量优先落在校内节点上——校内同学走内网直连，校外同学通过学校 WebVPN 自动降级访问，彻底省去昂贵的公网带宽开销。
- **配置即入网**：未来每新增一台校内硬件，只需部署二进制 + 一份 `config.toml` + `systemd` 自启动，即可自动接入集群。

## 命名与组件总览

仓库名取自希腊神话中的**奥林匹斯山（Olympus）**，作为各类自研基础组件的栖息地；首批包含 **3 个核心子项目**：

| 图标 | 组件 | 神话原型 | 部署位置 | 核心职责 | 文档 |
|:---:|---|---|---|---|---|
| <img src="./assets/icons/atlas.svg" width="44" alt="atlas" /> | **atlas** | 阿特拉斯（擎天巨神 / 地图集） | 阿里云轻量服务器（控制面） | 类 Nacos 服务注册与发现中心、来源标记与路由调度；二期扩展类 `frps` 反向隧道接收端 | [atlas/README.md](./atlas/README.md) |
| <img src="./assets/icons/hermes.svg" width="44" alt="hermes" /> | **hermes** | 赫尔墨斯（神使 / 边界穿越之神） | 每台校内主机（香橙派等，systemd 自启） | **两部分**：① 校园网 IP 自动探测、健康检查与心跳上报；② 类 `frpc` 的 TCP 反向转发模块（运维 SSH 等） | [hermes/README.md](./hermes/README.md) |
| <img src="./assets/icons/charon.svg" width="44" alt="charon" /> | **charon** | 卡戎（冥河摆渡人） | 客户端（`charon-core` + `charon-app`） | 底层统一登录与智能路由底座（`charon-core` 供 `charon-app` 与 `XJTU-Login-Core` 共同依赖），优先校内直连、不通自动降级 WebVPN；远期支持 Slint GUI 与本地 TUN | [charon/README.md](./charon/README.md) |

## 总体架构

```text
                    [客户端：charon（未来集成进 xjtu-login-core）]
                                         │
             ┌───────────────────────────┴───────────────────────────┐
             │ ① 请求路由调度（带出口 IP）                              │
             ▼                                                       │
┌──────────────────────────────────────┐                             │
│         atlas（云端统筹 / 2C2G）       │                             │
│  • 服务注册表（节点名 → 校园网 IP:Port） │                             │
│  • 心跳保活与健康摘除                   │                             │
│  • 来源判断（交大出口 IP 粗标记）        │                             │
│  • [二期] 反向 TCP 隧道接收（运维层）    │                             │
└──────────────────┬───────────────────┘                             │
                   │ 心跳上报（HTTP） / [二期] 反向 TCP 隧道            │
       ┌───────────┴───────────┐                                     │
       ▼                       ▼                                     ▼
[hermes @ orangepi-1]    [hermes @ node-2...]            ② 客户端按策略访问业务：
• 自动探测校园网 DHCP IP   • 一份 config.toml 入网          • 优先：校内直连（短超时）
• 本机服务健康检查与上报   • systemd 开机自启               • 降级：走学校 WebVPN 访问同节点
• [二期] 类 frpc 转发 22                                  • [远期] 本地 TUN 接管 *.xjtu-launcher.cn
```

## 目录结构

```text
xjtu-olympus/
├── Cargo.toml        # Cargo Workspace 根配置与共享依赖
├── README.md         # 总览文档（本文件）
├── assets/icons/     # 三组件 Night Edition 矢量图标（SVG / PNG / 家族预览图）
├── docs/             # 需求规格、总架构与三组件详细设计文档
├── deploy/           # systemd 部署服务模板
├── proto/            # 三端共享协议结构体（只依赖 serde，已完成 v0.1）
├── atlas/            # 云端注册中心与调度端（含 atlas.example.toml）
├── hermes/           # 校内节点守护进程（含 hermes.example.toml）
└── charon/           # 客户端消费与智能路由模块（未来支持 TUN）
```

## 设计文档

- [01. 需求规格与总体架构设计](./docs/01-requirements-and-architecture.md)
- [02. `atlas` 详细设计（云端注册与调度中心）](./docs/02-atlas-design.md)
- [03. `hermes` 详细设计（校内节点守护进程）](./docs/03-hermes-design.md)
- [04. `charon` 详细设计（客户端消费与智能路由）](./docs/04-charon-design.md)

## 分阶段路线图

- **阶段 0（当前）**：仓库初始化、三组件 Cargo Workspace 脚手架与架构文档对齐。
- **阶段 1（v0.1 业务闭环）**：
  - `atlas`：节点心跳注册、过期摘除、`/route` 路由调度与来源 IP 标记；
  - `hermes`（部分 A）：读取 `config.toml`，自动获取本机校园网 IP 与健康检查并定时上报；
  - `charon`（CLI / Library Demo）：查 `atlas` → 校内直连探测 → 失败自动降级走学校 WebVPN。
- **阶段 2（v0.2 运维隧道）**：
  - `hermes`（部分 B）+ `atlas` 隧道服务端：实现轻量类 `frpc`/`frps` 反向 TCP 转发，统一接管校内节点 SSH 等运维端口映射，配合 `systemd` 一键自启。
- **阶段 3（v0.3 生态集成）**：
  - 将 `charon` 核心库正式集成到 `XJTU-Login-Core`，为 `XJTU-Launcher` 社区提供透明访问底座。
- **远期畅想（v1.x）**：
  - 为 `charon` 增加本地 TUN 分流虚拟网卡模式，登录后按域名规则（如 `*.xjtu-launcher.cn`）系统级接管流量并自动直连/降级。

## 实测资源占用（`v0.0.1` 单线程生产环境）

基于静态链接 `musl` Release 二进制（纯 `rustls` + Tokio `current_thread` 单线程事件循环，零外部运行库依赖）在真实生产环境运行后的 `ps` / `/proc/<pid>/status` 实测值：

| 组件 | 部署环境 | 架构 / 产物大小 | CPU 占用 | 常驻内存（`VmRSS`） | 峰值内存（`VmHWM`） | 线程数 |
|---|---|---|---|---|---|---|
| **atlas** | 阿里云轻量（2C2G, Alibaba Cloud Linux 3） | `x86_64-musl` / `1.4 MB` | `0.0%` | **2.6 MB** (`2644 kB`) | `2.6 MB` (`2708 kB`) | **`1`** |
| **hermes** | 香橙派 1（openEuler, 校园网 `wlan0`, 监控 5 项服务） | `aarch64-musl` / `2.3 MB` | `0.0%`（稳态） | **4.0 MB** (`4064 kB`) | `4.0 MB` (`4064 kB`) | **`1~2`**（DNS 临时阻塞池） |

## 当前状态

> ✅ **三组件 `v0.0` 闭环已全部实现**：
> - `proto`、`atlas`（`v0.0.1` 单线程版，已上线 `https://atlas.xjtu-launcher.cn/` 含 1 秒倒计时 Web 面板）与 `hermes`（`v0.0.1` 单线程版，已上线香橙派 1 监控 5 项服务）均已在生产环境稳定运行；
> - `charon` **`v0.0.0`** 已实现核心库（`CharonClient` + Atlas 路由缓存与直连冷却 + 交大 WebVPN AES-128-CFB 编解码 + `auto/direct/webvpn` 三模式）及 CLI / 无界面本地摆渡代理，并通过 20 项全仓测试与线上 `atlas` 实测；后续将补齐 CAS 自动登录、Slint GUI 与 `v0.2` 反向隧道。

```bash
# 校验整个 Workspace 编译与协议单元测试
cargo test
```
