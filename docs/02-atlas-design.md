# Atlas 注册中心

Atlas 在内存中维护校内服务目录。Hermes 负责登记节点，客户端按服务名查找可用实例。页面和文件由客户端向校内服务请求。启动命令见 [Atlas](../atlas/README.md)，配置字段见 [配置模板](../atlas/atlas.example.toml)。

## 注册与租期

[注册表](../atlas/src/registry.rs) 以 `(group, node_id)` 为键，每个节点保存校园 IP、服务列表和最近一次心跳的本机时间。相同节点续租时覆盖旧记录。地址和服务保持不变时，仅更新最近心跳时间，避免每次续租都让客户端重新下载目录。

- `ttl` 决定节点记录可用多久。健康实例查询会直接排除过期节点。
- `evict_interval` 决定后台清理频率。主动注销直接移除对应节点。
- 服务健康状态与节点租期分别判断。节点持续上报时，单项服务仍可能不可用。
- Atlas 重启后，在线节点通过下一次成功心跳重新登记。

## 选择接口

| 目的 | 请求 | 返回内容 |
|---|---|---|
| 登记或续期 | `POST /api/v1/heartbeat` | 确认结果和租期 |
| 主动退出 | `POST /api/v1/deregister` | 注销结果 |
| 查询单项服务 | `GET /api/v1/route` | 指定分组和服务的健康实例及访问建议 |
| 获取目录 | `GET /api/v1/nodes` | 节点、服务状态、版本和租期，可按分组筛选 |

四个接口使用 `X-XJTU-Atlas-Secret`。协议字段和缺省值见 [Proto](../proto/README.md)。监控页通过 `/api/v1/web/status` 读取状态，使用独立的面板账号与 HTTP Basic 认证。

## 客户端来源与缓存

[来源识别](../atlas/src/client_ip.rs) 默认可以使用 TCP 对端地址。启用 `trust_proxy_headers` 时，依次检查 `X-Real-IP`、`X-Forwarded-For` 首项和对端地址。仅在可信反向代理覆盖这些请求头且客户端无法绕过代理时开启。命中 `campus_cidrs` 的来源得到 Direct 建议，其他来源得到 Proxy 建议。

[目录响应](../atlas/src/http/handlers.rs) 的 ETag 包含修订号、分组、访问建议和客户端 IP。客户端提交 `If-None-Match` 后，匹配时收到 304 并复用快照。切换网络后即使节点不变，访问建议也可能变化。

## 反向隧道设计草案

反向 TCP 隧道尚未实现。

二期将引入 `tokio-rustls` + `yamux`，在 `tunnel/mod.rs` 中预留：
- `TunnelServer`：监听独立隧道端口（如 `0.0.0.0:9443`），与 `hermes` 建立 `yamux::Connection`。
- `TunnelRegistry`：维护 `remote_port -> TunnelSession` 映射，按需将公网运维端口转发至对应校内节点。
