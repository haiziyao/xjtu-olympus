# proto · Atlas 共享协议

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

[Atlas](../atlas/README.md)、[Hermes](../hermes/README.md) 和 [Charon](../charon/cli/README.md) 共用的路径、类型与校验规则。这里定义线上 JSON 契约，HTTP 收发与重试由各组件负责。

## 请求速查

四个接口默认发送 `X-XJTU-Atlas-Secret: X-XJTU-Atlas-Secret`，用于过滤无关请求，不提供身份认证。路径和默认组见 [constants.rs](src/constants.rs)。

| 请求 | 参数或请求体 | 响应 | 用途 |
|---|---|---|---|
| `POST /api/v1/heartbeat` | `HeartbeatRequest` | `HeartbeatResponse` | [登记或续租](src/api/heartbeat.rs)，返回 `ok` 与秒级 `ttl` |
| `POST /api/v1/deregister` | `DeregisterRequest` | `DeregisterResponse` | [按组和节点注销](src/api/heartbeat.rs) |
| `GET /api/v1/route?service=community-api&group=test` | `RouteQuery` | `RouteResponse` | [按服务取健康实例](src/api/route.rs)及访问建议 |
| `GET /api/v1/nodes?group=test` | `NodesQuery` | `NodesResponse` | [目录快照](src/api/nodes.rs)，包含节点、服务健康状态、版本和租期 |

## 容易混淆的约定

- 心跳、注销和路由查询省略分组时默认使用 `test`。`nodes` 省略分组时查询全部分组。
- `HeartbeatRequest::validate()` 检查单节点最多 128 项服务，以及名称唯一性。节点可以上报不健康的服务，路由查询会筛选健康实例。
- [公共类型](src/types.rs) 将服务名、分组、节点、端口和请求识别值分开表示。协议值为 `http`、`https`、`tcp`，访问建议为 `direct`、`proxy`。`ServiceInstance::base_url()` 会处理 IPv6 地址的方括号。
- 目录客户端可以保存响应的 `ETag`，下次通过 `If-None-Match` 发送。收到 304 时复用原快照，无需解析响应体。缺省的 `client_ip` 在快照中表示为 `None`。

## 分组示例

[Hermes 模板](../hermes/hermes.example.toml) 上报 `test` 组的 `community-api`。查询该实例使用 `GET /api/v1/route?service=community-api&group=test`。桌面端读取 `GET /api/v1/nodes?group=prod`，再按[站点范围](../charon/runtime/README.md#哪些站点能接入)筛选实例。排查时请区分协议缺省值和调用方明确传入的值。

## 修改协议

先改对应的请求或响应结构，检查旧数据缺省字段能否反序列化，再同步生产端与消费端。工作区根目录执行 `cargo test -p proto -p atlas -p hermes -p charon`。独立目录客户端可另跑 `cargo test -p xjtu-charon-core --features atlas`。

[工作区](../README.md)
