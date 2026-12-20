# Atlas · 服务注册中心

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

Atlas 接收 [Hermes](../hermes/README.md) 的心跳，按分组和节点维护内存目录。客户端从目录取得健康实例、地址和访问建议，随后自行连接服务。Atlas 重启后，目录随各节点下一次心跳恢复。

## 启动一个本地实例

从仓库根目录复制 [配置模板](atlas.example.toml)。以下本地文件名已由 Git 忽略。

```sh
cp -n atlas/atlas.example.toml atlas/atlas.local.toml
chmod 600 atlas/atlas.local.toml
```

先修改 `web_username` 和 `web_password`。本地调试保留 `listen_address = "127.0.0.1:9000"`，并将 `trust_proxy_headers` 设为 `false`。仅当可信反向代理负责覆盖来源头且客户端无法绕过代理时才启用该选项。

```sh
cargo run -p atlas -- --config atlas/atlas.local.toml
```

打开 [本机面板](http://127.0.0.1:9000/) 并用面板账号查看节点。首次启动列表为空属于正常现象。启动 Hermes 后，检查分组、节点 IP、心跳时间和每项服务的健康状态。省略 `--config` 时读取当前目录的 `atlas.toml`。

## 从目录到浏览器

| 要确认什么 | 查看哪里 |
|---|---|
| 节点是否还在续租 | 面板中该节点的分组、最近一次心跳和 IP |
| 服务是否有健康实例 | [路由查询](../charon/cli/README.md#查询一项已注册的服务)，明确传入节点上报时使用的分组 |
| 当前电脑能否访问首页和数据接口 | [Charon 桌面应用](../charon/app/README.md#第一次接入) 的「重新检测」 |

[Hermes 模板](../hermes/hermes.example.toml) 使用 `test`，桌面端查询 `prod`。同名服务在不同组里有各自的实例列表。

## 查询和排错

| 现象 | 先检查 |
|---|---|
| API 返回 401 | 四个[目录接口](../proto/README.md#请求速查)检查 `X-XJTU-Atlas-Secret` 请求头。该识别值是公开的，不能证明调用方身份。面板状态接口 `/api/v1/web/status` 单独使用 HTTP Basic 认证。 |
| 能看到节点，查不到服务 | 核对 `group`、服务名和 `healthy`。`route` 返回健康实例，`nodes` 保留不健康服务的状态 |
| 节点反复消失 | 模板租期 `ttl` 为 45 秒，后台每 10 秒清理过期节点。为心跳间隔和网络抖动留出余量 |
| 访问建议不符合预期 | 核对客户端来源和 `campus_cidrs`。命中时建议 `Direct`，其余建议 `Proxy`。这项判断与学校站点的 Auto 探测独立 |

## 部署与维护

内置监听器提供 HTTP。跨主机部署时通过受控的 HTTPS 入口转发，避免明文传输面板凭据。配置路径和运行用户见 [systemd 模板](../deploy/systemd/atlas.service.example)。

执行 `cargo test -p atlas` 验证注册表与接口。当前注册中心提供服务发现，反向 TCP 隧道仍在规划中。

[协议](../proto/README.md) · [节点上报](../hermes/README.md) · [工作区](../README.md)

## 客户端兼容性

`/api/v1/nodes` 和 `/api/v1/route` 返回的 `request_advice` 将来可能废弃。该字段只反映本次目录查询的来源网络。新客户端应在本机选择通道，切换网络无需刷新服务目录。
