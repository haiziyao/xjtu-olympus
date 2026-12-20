<p>
  <img src="../assets/icons/atlas.svg" width="72" alt="atlas icon" />
</p>

# atlas

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

> **阿特拉斯（Atlas）** —— 托举天地的擎天巨神，亦意为“地图集”。  
> `atlas` 是 `xjtu-olympus` 的**云端注册中心与路由调度服务**，部署在公网轻量云服务器（如 2C2G 阿里云）上。

## 定位与目标

`atlas` 借鉴 **Nacos** 的服务注册与发现思想，但刻意保持极度轻量，只做控制面与调度，不扛社区大流量：

1. **节点与服务注册中心（v0.1）**
   - 接收校内各 `hermes` 节点定时上报的心跳，记录其最新校园网内网 IP（应对校园网 DHCP 动态变动）、服务名称、监听端口与健康状态。
   - 自动维护租约 TTL：节点超过超时阈值未续租则标记为不健康并从路由池摘除。
   - 统一为节点分配/维护可读标识（如 `orangepi-1`）及服务名映射。
2. **来源判断与智能路由下发（v0.1）**
   - 面向消费端 `charon` 提供路由查询接口。
   - 结合请求来源公网 IP（如是否属于交大出口网段）给出 `campus_hint`（校内/校外倾向标记），并下发按健康状态/策略排序的可用校内节点列表。
3. **反向 TCP 隧道接收端（v0.2，类 `frps`）**
   - 接收校内 `hermes` 主动发起的反向隧道连接，将云端指定端口映射回对应校内节点的本地端口（如 SSH `22` 端口），解决校外运维无法穿透校园网 NAT 的问题。
4. **轻量鉴权与观测（v0.1+）**
   - 基于共享 Token 校验节点注册权限，避免非法节点注入。
   - 提供只读状态接口，便于查看当前在线节点数量、最新 IP、心跳延迟与健康状态。

## 规划接口草案（待细化）

- `POST /api/v1/heartbeat`：校内 `hermes` 节点注册与心跳续租
- `GET /api/v1/route?service=<name>`：消费端 `charon` 查询路由建议与健康节点列表
- `GET /api/v1/nodes`：查看当前集群节点注册表状态（需鉴权）
- `[v0.2]` 独立隧道控制/数据端口：对接 `hermes` 的类 `frpc` TCP 转发模块

## 部署与运行形态

- 单一静态编译二进制 + 一份 `atlas.toml` 配置文件。
- 通过 `systemd` 托管运行，前端可配合 Nginx 提供 HTTPS 与域名入口。

## 当前状态

> ✅ **v0.0 已实现并通过联调验收**：支持 `(group, node_id)` 内存注册表、`X-XJTU-Atlas-Secret` 请求头中间件鉴权、`/heartbeat` / `/deregister` / `/route` / `/nodes` 4 个接口、CIDR 校内来源建议与后台 TTL 自动摘除；v0.2 反向隧道服务端预留于 `src/tunnel/`。
