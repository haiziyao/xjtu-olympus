<p>
  <img src="../assets/icons/charon.svg" width="72" alt="charon icon" />
</p>

# charon

> **卡戎（Charon）** —— 冥河摆渡人，负责渡过边界。  
> `charon` 是整个西交生态的**统一登录与智能传输底座**，包含 **`charon-core`** 与 **`charon-app`** 两部分。

## 架构定位

- **`charon-core`（底层核心库）**：封装西交账号密码登录、会话管理、`atlas` 路由查询与“校内直连 / 无痛转 WebVPN”自动访问，同时单独暴露显式直连与显式 WebVPN 接口。
- **`charon-app`（轻量独立程序）**：依赖 `charon-core`，支持**无界面纯后台服务**与**带轻量 GUI 客户端**两种运行形态，远期承载本地分流 / TUN 能力。
- **与 `XJTU-Login-Core` 的关系**：`XJTU-Login-Core` **依赖 `charon-core`**，在其之上封装各类校园业务便利 API（思源、教务、社区等）。

详细设计见：[docs/04-charon-design.md](../docs/04-charon-design.md)。

## 当前状态

> ✅ **`v0.0.0` 已实现并通过全量单测、线上 `atlas` 联调与 Slint 桌面界面构建**：
> - 提供可复用 Rust 库（`charon::CharonClient`）：封装西交统一身份认证（CAS RSA + MFA 检测 → WebVPN 会话登录与校验）、对接 `atlas` 路由发现、30s 路由缓存、60s 校内直连失败冷却、真实交大 WebVPN（AES-128-CFB）URL 编解码，以及 `request_auto` / `request_direct` / `request_webvpn` 三套访问接口；
> - 提供两种形态：
>   1. **无界面 CLI / 本地摆渡代理**（`charon route` / `charon vpn-url` / `charon request` / `charon proxy`）；
>   2. **Slint 轻量桌面登录客户端**（`charon-gui`，通过 `--features gui` 启用，Night Edition 风格，支持西交 NetID 登录 WebVPN、一键实测香橙派 `/health` 与本地摆渡代理开关）。

## 快速上手

```bash
# 0. 启动 Slint 轻量桌面登录与两层摆渡界面（推荐！）
cargo run -p charon --bin charon-gui --features gui

# 1. CLI 启动两层服务（Layer 1 私有 DNS :15353 + Layer 2 Host 路由转发 :8080）
cargo run -p charon -- daemon --group prod --zone hub.xjtu.cn

# 2. 管理 macOS 局部 Split DNS（仅接管 *.hub.xjtu.cn，绝不碰全局 DNS）
sudo cargo run -p charon -- dns install --zone hub.xjtu.cn --port 15353
cargo run -p charon -- dns status --zone hub.xjtu.cn
sudo cargo run -p charon -- dns cleanup --zone hub.xjtu.cn

# 3. 查线上 atlas 路由及自动换算出的 WebVPN 地址
cargo run -p charon -- route community-api --group prod

# 4. 单独编解码交大 WebVPN URL
cargo run -p charon -- vpn-url http://10.69.254.9:8080/health
```
