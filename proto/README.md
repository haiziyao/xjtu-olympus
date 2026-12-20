# proto

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

`xjtu-olympus` 的共享协议定义库，由 `atlas`、`hermes`、`charon` 共同依赖。  
只依赖 `serde`（测试依赖 `serde_json`），不引入网络与异步运行时。

## v0.1 协议约定

### 路径与默认常量
- `PATH_HEARTBEAT = "/api/v1/heartbeat"`
- `PATH_DEREGISTER = "/api/v1/deregister"`
- `PATH_ROUTE = "/api/v1/route"`
- `PATH_NODES = "/api/v1/nodes"`
- `HEADER_ATLAS_SECRET = "X-XJTU-Atlas-Secret"`（服务注册、主动注销与节点观测接口的识别/过滤请求头）
- `DEFAULT_GROUP = "test"`（所有含 `group` 字段的请求/响应未传时默认回落为 `"test"`）

### 公共枚举（`#[serde(rename_all = "snake_case")]`）
- `Protocol`：`Http` | `Https` | `Tcp`
- `RequestAdvice`：`Direct`（建议先校内直连） | `Proxy`（建议直接走代理 / WebVPN）

### 1. 心跳注册与主动注销（`hermes` → `atlas`）
- `LocalService`：`service_name: String`、`protocol: Protocol`、`port: u16`、`healthy: bool`
- `HeartbeatRequest`：`group: String`（默认 `"test"`）、`node_id: String`、`campus_ip: String`、`services: Vec<LocalService>`、`timestamp: u64`
- `HeartbeatResponse`：`ok: bool`、`ttl: u64`（单位：秒）
- `DeregisterRequest`：`group: String`（默认 `"test"`）、`node_id: String`
- `DeregisterResponse`：`ok: bool`

### 2. 路由查询（`charon` → `atlas`）
- `ServiceInstance`：`node_id: String`、`protocol: Protocol`、`host: String`、`port: u16`（提供 `base_url(&self) -> String`）
- `RouteResponse`：`group: String`（默认 `"test"`）、`service_name: String`、`client_ip: String`、`request_advice: RequestAdvice`、`instances: Vec<ServiceInstance>`

### 3. 节点观测（运维查看）
- `NodeSummary`：`group: String`（默认 `"test"`）、`node_id: String`、`campus_ip: String`、`services: Vec<LocalService>`、`last_seen_secs_ago: u64`
- `NodesResponse`：`nodes: Vec<NodeSummary>`
