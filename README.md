# xjtu-olympus

[![CI](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml/badge.svg)](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/haiziyao/xjtu-olympus?label=release)](https://github.com/haiziyao/xjtu-olympus/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-2024%20Workspace-orange?logo=rust)](https://www.rust-lang.org/)

面向西安交通大学（XJTU）校园生态的自研分布式边缘基础设施与智能网络接入套件（Rust Workspace）。

用**单台低配云主机做控制面**统筹分布在校内的自有硬件（如香橙派及更多校内节点），让用户在**校内宿舍直连**、在**校外经交大 WebVPN 无感摆渡**，无论身处何处，浏览器直接输入 **`https://welcome.hub.xjtu.cn`** 等私有域名即可免端口、绿锁直达校内服务。

---

## 组件总览

仓库名取自希腊神话中的**奥林匹斯山（Olympus）**，包含 **3 个核心运行时组件** 与 **1 个共享协议 crate**：

| 图标 | 组件 | 神话原型 | 部署位置 | 核心职责 | 文档 |
|:---:|---|---|---|---|---|
| <img src="./assets/icons/atlas.svg" width="44" alt="atlas" /> | **atlas** | 阿特拉斯（擎天巨神 / 地图集） | 云端控制面（如 2C2G 轻量服务器） | 4 个统一由 `X-XJTU-Atlas-Secret` 识别的 API（`heartbeat`/`deregister`/`route`/`nodes`，其中 `/nodes` 支持 `ETag`/`304` 增量同步）与自研登录 Web 监控面板 | [atlas/README.md](./atlas/README.md) |
| <img src="./assets/icons/hermes.svg" width="44" alt="hermes" /> | **hermes** | 赫尔墨斯（神使 / 边界穿越者） | 校内边缘节点（香橙派等，`systemd` 自启） | 自动探测校园网 `10.x` DHCP 地址、定时 TCP 端口健康检查并向 Atlas 上报节点与服务状态 | [hermes/README.md](./hermes/README.md) |
| <img src="./assets/icons/charon.svg" width="44" alt="charon" /> | **charon** | 卡戎（冥河摆渡人） | 用户端（macOS / Windows / Linux，GUI & 无 UI 纯服务） | **Layer 1 私有 Split DNS** + **Layer 2 七层按 Host/HTTP2 路由** + **本机独立 Root CA 全站 HTTPS** + **WebVPN 自动认证与响应清洗** | [charon/README.md](./charon/README.md) |
| — | **proto** | 共享契约 | 全组件编译期依赖 | 三端共享的协议结构体（仅依赖 `serde`） | [proto/src/lib.rs](./proto/src/lib.rs) |

---

## 工作原理（全链路）

```text
浏览器访问 https://welcome.hub.xjtu.cn（无需加端口，不影响普通上网与 Clash）
  │
  ├─① Layer 1 · 私有 Split DNS（仅接管 *.hub.xjtu.cn，域外一律 REFUSED）
  │    • 携带 X-XJTU-Atlas-Secret 从 Atlas GET /api/v1/nodes 同步节点与服务快照（ETag / 304 省流）
  │    • 解析到 Charon 专属回环地址 127.0.254.x（不占用 localhost:80/443）
  │
  ├─② 四层 80 / 443 回环桥接 + 本地 TLS 终结
  │    • 受控桥接进程（含父进程看门狗，退出 500ms 自动销毁）将 127.0.254.x:80/443 转至随机空闲端口
  │    • 每台设备独立生成 ECDSA P-256 Root CA（内置 X.509 NameConstraints 仅限 *.hub.xjtu.cn）
  │    • rustls + hyper 终结 TLS（支持 HTTP/2 + HTTP/1.1），零全局 HTTPS MITM
  │
  ├─③ Layer 2 · 七层按 Host / :authority 透明路由
  │    • welcome.hub.xjtu.cn  ──▶ orangepi-1 (10.69.254.9:18081)
  │    • chat.hub.xjtu.cn     ──▶ orangepi-1 (10.69.254.9:18082)
  │    • openlife.hub.xjtu.cn ──▶ orangepi-1 (10.69.254.9:18083)
  │    • hub.xjtu.cn          ──▶ Charon 本地实时节点与服务总览页
  │
  └─④ 智能选路传输
       ├── 校内网络：显式 no_proxy 短超时直连校园网内网 IP（免绕行代理）
       └── 校外网络：自动 AES-128-CFB 改写交大 WebVPN URL 并携带登录会话转发，
                     返回时反向清洗 WrdVPN 脚本注入（vpn_eval / main.js）与加密链接，
                     HTTPS 访问下自动保持站内跳转为 https:// 绿锁
```

---

## 核心特性

- **严格最小接管（Split DNS）**：仅接管私有后缀（默认 `hub.xjtu.cn`），绝不修改系统全局 DNS；非目标域名一律返回 `REFUSED`，普通互联网流量零干扰。
- **全站本地 HTTPS（零全局 MITM）**：每台设备首次开启通道时本地生成独立 ECDSA P-256 Root CA（私钥 `chmod 600` 永不外发），强制写入 X.509 **`NameConstraints`** 仅允许签发目标私有域名，叶子证书有效期 365 天（符合 Apple / Chrome ≤ 398 天规范），开启自动信任、关闭彻底移除。
- **与第三方代理软件和平共处**：开启「校园通道」自动把 `hub.xjtu.cn`、`*.hub.xjtu.cn` 与专属回环 IP 写入系统代理绕过列表；macOS 内置轻量代理绕过守卫，防止 Clash Verge 等软件在网卡变动或切 Wi-Fi 时重置绕过规则。
- **全自动防端口冲突**：内部 HTTP / HTTPS 摆渡绑定系统分配的随机空闲端口（`127.0.0.1:0`），DNS 端口冲突自动回退，回环 IP 自动探测 `127.0.254.1..254` 中 `80`/`443` 均空闲的地址；若本机 80/443 被全局占用则自动优雅降级。
- **协议级 WebVPN 响应清洗**：校外经交大 WrdVPN 访问时，自动剔除 WebVPN 注入的 `__vpn_*` 配置与 `/wengine-vpn/js/main.js`，解包内联 `vpn_eval(...)`，并把 HTML / JS / CSS / `Location` 中的加密路径还原为原始 URL，站内任意跳转与 `fetch` API 均无缝工作。
- **桌面极简 GUI + 无 UI 纯服务双形态**：
  - `charon-gui`：基于 Slint（纯 Rust 渲染，Linux 零 Qt 依赖），支持账密自动落盘（`chmod 600`）、交大 CAS 图形验证码自动弹出、一键「校园通道」总开关、开机自启与日志文件快速跳转；
  - `charon`：零 GUI 依赖纯服务守护进程，支持 `charon.toml` 自动登录、每 15 分钟会话自动续期、`--manage-channel` 一键托管与 `systemd` 单元生成。

---

## 快速开始

### 1. 预编译发布包（发布稳定版后可用）

当前项目处于打磨测试期，请优先参考下方「从源码编译」；正式发版后可在 **[GitHub Releases](https://github.com/haiziyao/xjtu-olympus/releases)** 获取以下全平台构建包（附 `SHA256SUMS.txt` 校验）：

| 平台与架构 | 桌面 GUI 版 (`charon-gui`) | 无 UI 纯服务 / CLI 版 | 包体参考 |
|---|---|---|---|
| **macOS Apple Silicon** (`arm64`) | `charon-gui-aarch64-apple-darwin.tar.gz` | `charon-aarch64-apple-darwin.tar.gz` | GUI ~10.7 MB / CLI ~4.5 MB |
| **macOS Intel** (`x86_64`) | `charon-gui-x86_64-apple-darwin.tar.gz` | `charon-x86_64-apple-darwin.tar.gz` | GUI ~11.0 MB / CLI ~4.7 MB |
| **Windows 64-bit** (`x86_64`) | `charon-gui-x86_64-pc-windows-msvc.zip` | `charon-x86_64-pc-windows-msvc.zip` | GUI ~10.4 MB / CLI ~4.4 MB |
| **Linux Desktop** (`x86_64-gnu`) | `charon-gui-x86_64-unknown-linux-gnu.tar.gz` | — | GUI ~13.7 MB（纯 Rust 渲染，免 Qt） |
| **Linux 静态无 UI** (`x86_64-musl`) | — | `atlas` / `hermes` / `charon` (`x86_64-unknown-linux-musl.tar.gz`) | `atlas` ~1.9 MB / `hermes` ~2.8 MB / `charon` ~4.4 MB |
| **Linux ARM64 静态无 UI** (`aarch64-musl`) | — | `atlas` / `hermes` / `charon` (`aarch64-unknown-linux-musl.tar.gz`) | `atlas` ~1.7 MB / `hermes` ~2.6 MB / `charon` ~4.0 MB |

### 2. 桌面版使用（`charon-gui`）

1. 运行 `charon-gui`（Windows 无黑框直接弹出界面）；
2. 输入交大 **NetID + 密码**（输入即自动保存至本地 `charon.toml`，权限 `600`），点击 **「登录」**（如触发 CAS 图形验证码会自动在下方展开）；
3. 打开 **「校园通道」** 开关并完成一次管理员授权 → 点击顶部 **「打开主页 ↗」**，浏览器直接免端口绿锁访问：
   - `https://welcome.hub.xjtu.cn`（Olympus 门户与节点实时遥测）
   - `https://chat.hub.xjtu.cn`（校内多频道聊天室）
   - `https://openlife.hub.xjtu.cn`（交大开放生活志）
   - `https://hub.xjtu.cn`（本地节点与在线服务总览）

关闭 **「校园通道」** 后，Split DNS、代理绕过、回环别名、端口桥接与本地 Root CA 会全部自动清除还原。

### 3. 无 UI 纯服务模式（服务器 / 终端用户）

```bash
# 1. 生成本地配置文件模板（Unix: ~/.config/xjtu-olympus/charon.toml，chmod 600）
charon init-config

# 2. 编辑 charon.toml 填入 username / password / atlas_url 后，一键启动双层服务并托管系统网络
sudo charon daemon --manage-channel

# 3. （Linux）一键生成 systemd 服务单元模板
charon service print-systemd
```

### 4. 从源码编译与运行测试

```bash
# 运行整个 Workspace 的 33 项单元测试（含本地 HTTPS 握手与 X.509 校验）
cargo test --workspace

# 仅编译无 UI 纯服务版（零 GUI / Slint 依赖）
cargo build --release -p charon --bin charon

# 编译并运行桌面 GUI 版
cargo run -p charon --bin charon-gui --features gui
```

---

## 跨平台原生网络机制与可逆性

所有平台层改动均为**非持久化或可精确回滚**（绝不修改 `/etc/hosts`、绝不覆写系统全局 DNS）：

| 能力 | macOS | Linux | Windows |
|---|---|---|---|
| **局部 Split DNS** | `/etc/resolver/<zone>`（带哨兵头 + `timeout 2`） | 临时 `charon0` dummy 网卡 + `systemd-resolved` 路由域 `~<zone>` | 原生 NRPT（`Add-DnsClientNrptRule`，带托管 `Comment`）+ UDP 53 桥接 |
| **免端口 80 / 443** | `lo0 alias 127.0.254.x` + `launchctl submit` 内存任务（含 500ms 看门狗） | `127.0.254.x` 回环转发桥（含看门狗） | `127.0.254.x` 隐藏后台转发桥（同进程承载 80/443/53） |
| **本地 Root CA 信任** | `security add-trusted-cert` → `System.keychain`（关闭自动 `delete-certificate`） | 自动适配 Debian/Ubuntu、RHEL/Fedora/openEuler、Arch 系统信任库 | `certutil -addstore -f Root`（关闭按固定 CN 移除） |
| **代理软件绕过** | `networksetup -setproxybypassdomains` + 轻量后台防重置守卫 | 按应用环境变量 / 代理规则直连 | `HKCU\...\Internet Settings\ProxyOverride` |
| **开机自启动** | `~/Library/LaunchAgents/cn.xjtu-launcher.charon.plist` | `~/.config/autostart/cn.xjtu-launcher.charon.desktop` | `HKCU\...\Run\XJTU-Olympus-Charon` |

---

## 实测生产资源占用

基于静态链接 `musl` Release 二进制（纯 `rustls` + Tokio `current_thread` 单线程事件循环，零外部运行时依赖）在真实生产环境运行后的 `ps` / `/proc/<pid>/status` 实测值：

| 组件 | 部署环境 | 架构 | CPU 占用 | 常驻内存 (`VmRSS`) | 峰值内存 (`VmHWM`) | 线程数 |
|---|---|---|---|---|---|---|
| **atlas** | 阿里云轻量（2C2G, Alibaba Cloud Linux 3） | `x86_64-musl` | `0.0%` | **2.6 MB** (`2644 kB`) | **2.6 MB** (`2708 kB`) | **`1`** |
| **hermes** | 香橙派 1（openEuler, 校园网 `wlan0`, 监控 5+ 服务） | `aarch64-musl` | `0.0%`（稳态） | **4.0 MB** (`4064 kB`) | **4.0 MB** (`4064 kB`) | **`1~2`** |

---

## 目录结构

```text
xjtu-olympus/
├── Cargo.toml                 # Cargo Workspace 根配置与共享依赖
├── .github/workflows/         # 三平台 CI (ci.yml) 与全平台自动发版 (release.yml)
├── assets/icons/              # 三组件 Night Edition 矢量图标（SVG / PNG）
├── docs/                      # 需求规格、总架构与三组件详细设计文档
├── deploy/systemd/            # atlas / hermes 生产级 systemd 服务模板
├── proto/                     # 共享通信协议与数据结构（serde）
├── atlas/                     # 云端注册中心、健康摘除、目录接口与 Web 面板
├── hermes/                    # 校内节点守护进程（自动探测 IP + 端口探活 + 心跳）
└── charon/                    # 客户端（Split DNS / 本地 HTTPS / Host 代理 / WebVPN / 三平台适配 / Slint GUI）
```

### 设计文档

- [01. 需求规格与总体架构设计](./docs/01-requirements-and-architecture.md)
- [02. `atlas` 详细设计（云端注册与调度中心）](./docs/02-atlas-design.md)
- [03. `hermes` 详细设计（校内节点守护进程）](./docs/03-hermes-design.md)
- [04. `charon` 详细设计（客户端消费与智能路由）](./docs/04-charon-design.md)

---

## 路线图

- [x] **`v0.0` 生产闭环**：`proto`、`atlas`（上线 `https://atlas.xjtu-launcher.cn/`）、`hermes`（上线香橙派边缘节点）与 `charon` 核心直连/WebVPN 路由库。
- [x] **`v0.1` 两层架构与全平台分发**：Atlas `GET /api/v1/nodes` 增量同步与统一 `X-XJTU-Atlas-Secret` 识别头、Charon Layer 1 私有 Split DNS + Layer 2 按 Host 透明转发、WebVPN 响应反向清洗、Slint 极简 GUI、无 UI 纯服务守护模式与全平台 CI/Release 流水线。
- [x] **`v0.2` 全站本地 HTTPS**：每设备独立 Root CA（`NameConstraints` 域隔离）、三平台自动信任与清理、80/443 双端口桥接与 HTTP/2 全程绿锁升级。
- [ ] **`v0.3` 运维反向隧道与生态集成**：`hermes` + `atlas` 轻量类 `frpc`/`frps` TCP 反向隧道（校外 SSH/VNC 运维接入），并将 `charon` 内核集成进 `XJTU-Login-Core` / `XJTU-Launcher`。
