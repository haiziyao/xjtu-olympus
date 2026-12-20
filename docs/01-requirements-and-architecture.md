# Olympus 系统架构

校园应用通常需要解决两件事。第一件是让学生用自己的身份访问学校已有的系统，第二件是让同学在校内设备上部署的服务拥有稳定的访问地址。两条路径可以分别使用。

## 访问学校系统

[Login Core](../xjtu-login-core/README.md) 以账号为单位管理 CAS、直连和 WebVPN 会话。应用可以通过请求器访问具体网址，也可以启用 `service` 特性，按站点、领域或使用场景查询数据。[Demo](../demo/README.md) 从 crates.io 引入这个库，运行时无需连接 Atlas。

## 访问自建服务

以宿舍设备上的 Welcome 为例。设备重新联网时，校园网可能分配一个新地址。浏览器仍访问 `welcome.hub.xjtu.cn`。

```mermaid
sequenceDiagram
    participant H as Hermes
    participant A as Atlas
    participant C as Charon
    participant B as 浏览器
    participant S as 校内服务
    H->>S: 本机健康检查
    H->>A: 上报节点地址、服务与健康状态
    C->>A: 按分组查询目录
    A-->>C: 实例、租期和访问建议
    B->>C: 访问已接入的服务域名
    C->>S: 直连或经学校 WebVPN 访问
    S-->>C: 业务响应
    C-->>B: 返回页面
```

[Hermes](03-hermes-design.md) 每次上报前重新检测地址。[Atlas](02-atlas-design.md) 维护目录，业务数据由客户端向服务实例请求。[Charon](04-charon-design.md) 在目录有效期内解析并转发已获准的站点。Atlas 清理未续租的节点后，客户端在目录刷新时移除相应路由。

## 数据约定

| 概念 | 标识 | 用途 |
|---|---|---|
| 分组 | `group` | 隔离测试和正式目录。内部 API 另行检查固定识别头。 |
| 节点 | `(group, node_id)` | 一台主机在某个分组中的身份。更换 IP 时沿用同一标识。 |
| 服务 | `name` | 用户访问的逻辑名称，例如 `welcome`。 |
| 实例 | 节点地址、协议与端口 | 一个服务可以在多个节点上运行，客户端从健康实例中选择目标。 |

报文与默认值见 [Proto](../proto/README.md)。学校站点的 Auto 选路由 Login Core 处理。Charon 也通过 Login Core 在本机选择通道，切换网络无需重新拉取 Atlas 目录。

## 部署边界

- 校内主机保留 DHCP 配置。Hermes 负责上报地址，应用无需记录主机 IP。
- 固定识别头用于过滤无关请求。校园账号用于学校认证，Atlas 无需接收校园密码。
- 浏览器接入只覆盖受支持的站点。通用 TCP、SSH 端口转发和反向隧道不在这条访问路径内。
