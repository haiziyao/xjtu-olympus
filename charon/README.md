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

> ⏸️ 暂缓编码，待西交 WebVPN 链路验证跑通后再启动实现；当前先推进 `atlas` 与 `hermes`。
