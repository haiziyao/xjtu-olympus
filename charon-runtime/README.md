# Charon Runtime · 目录、会话与转发

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

[桌面应用](../charon-app/README.md) 通过 `DesktopSession` 使用校园会话与服务目录。运行时从 [Charon Core](../charon-core/README.md) 取得 Atlas 客户端与本地转发能力，通过 [Login Core](../xjtu-login-core/README.md) 管理认证。独立检查命令与桌面端共用这些组件。

## 选择检查方式

| 要确认什么 | 入口 | 实际检查范围 |
|---|---|---|
| Atlas 上报了哪些服务 | [服务目录](src/catalog.rs) | 读取目录与实例数，不访问各站点 |
| 从当前电脑能否取得页面 | 本文的 `--check` | 临时回环端口、TLS、转发与首页响应 |
| 首页和数据接口能否同时访问 | [桌面应用](../charon-app/README.md) → 概览 → 重新检测 | 每站点请求首页和一个只读 API |
| 浏览器是否已使用 Charon | 桌面应用 → 启动接入 | 完成系统授权和自检后，用浏览器访问目标域名并查看请求日志 |

只有「启动接入」需要授权更改系统设置。命令行检查和桌面端「重新检测」都通过临时回环端口访问站点。

## 哪些站点能接入

[桌面检测](src/desktop.rs) 逐一检查以下站点。若一个站点缺席或请求失败，提示会列出相应服务名，其他站点可单独查看结果。

| Atlas 服务名 | 浏览器域名 | 检测路径 |
|---|---|---|
| `welcome` | `welcome.hub.xjtu.cn` | `/` 和 `/api/info` |
| `chat` | `chat.hub.xjtu.cn` | `/` 和 `/api/messages` |
| `openlife` | `openlife.hub.xjtu.cn` | `/` 和 `/api/posts` |

桌面端读取 `prod` 组。[目录](src/directory.rs) 只为受支持的服务选择健康的 HTTP(S) 实例，地址须在 `10.0.0.0/8` 内，端口不能为零。其他服务可以出现在概览里，但不会自动获得浏览器接入权限。

## 从源码检查首页

`charon-runtime` 从 `$HOME/.config/xjtu-olympus/charon.toml` 读取以下字段。它不读取桌面端的保存密码和自定义 Atlas 配置。已有文件时请先核对字段，避免覆盖其他配置。

```toml
atlas_url = "https://atlas.xjtu-launcher.cn"
group = "prod"
dns_zone = "hub.xjtu.cn"
username = "<校园账号>"
password = "<校园密码>"
```

将尖括号中的账号和密码替换为本人的凭据。`atlas_url` 可省略，命令行检查只支持上面的 Atlas 地址与私有域。文件含明文凭据，请放在仓库外并限制为仅本人可读写。若不想在配置文件中写入校园密码，可在桌面应用中手动登录并取消记住密码。

从仓库根目录执行。命令会访问 Atlas 和实际站点，按需使用学校 WebVPN。

```sh
cargo run -p charon-runtime -- --check
```

检查输出中的 `hosts`、各站点 HTTP 状态、响应大小和 `title`。首页需要同时满足 `200 OK`、`title=true` 和 `vpn_runtime=false`。如果 `title=false`，应检查是否返回了登录页或页面标题已变化。命令结束后释放临时监听端口，日志只保留在本次进程中。

## 目录刷新与路由

- 运行时按租期的一半刷新目录，刷新间隔最长 30 秒。304 续用快照。网络异常时仅在旧快照有效期内继续使用。
- DNS 和 HTTPS 转发共用快照。服务下线后停止解析，仍使用旧地址的浏览器可能收到 503。新增站点需要重新启动接入并确认授权范围。
- Atlas 明确建议直连时使用 Direct，其他情况使用 WebVPN。同名服务取目录顺序中的首个合适实例，不因失败重放写入。
- [转发层](src/transport.rs) 分离浏览器与校园认证通道的 Cookie 和 Authorization。请求体与需要还原的 HTML 上限均为 8 MiB。当前不提供 WebSocket 或通用 TCP 转发。

## 系统接入与日志

| 平台 | 浏览器接入 | 日志目录 |
|---|---|---|
| macOS | 回环 UDP `127.0.0.1:15353`、独立回环 IP 的 TCP 443、分域解析与临时 SSL 信任 | `~/Library/Logs/Charon` |
| Windows | 独立回环 IP 的 UDP 53 和 TCP 443、精确域名 NRPT 规则与临时证书信任 | `%LOCALAPPDATA%\Charon\Logs` |
| Linux | 使用应用内检测 | `$XDG_STATE_HOME/charon/logs`，默认 `~/.local/state/charon/logs` |

桌面端分开记录浏览器请求与站点检测。排查访问失败时，先按域名和时间定位请求，再核对通道、目标地址、状态与错误分类。记录中的目标是选中的实例，连接失败时也可能出现。

[日志](src/logs.rs) 在响应流结束后入队。每类最近保留 2,000 条记录，JSONL 文件达到 4 MiB 时轮换，最多保留 3 份备份。无法写入时退回内存，队列拥堵时统计丢失条数。日志按操作系统用户共享，包含内网地址。分享前请脱敏。

## macOS 独立脚本与恢复


- 在 macOS 上运行 `charon-core/examples/atlas-macos.command`。先退出旧模拟服务。脚本依赖已有的分域配置和 Wi-Fi，要求一次 sudo。先自检，再在终端输入 yes，才会添加临时 SSL 信任和这次列出的精确域名代理例外。
- 访问 https://welcome.hub.xjtu.cn/ 、https://chat.hub.xjtu.cn/ 和 https://openlife.hub.xjtu.cn/ 。不需要独立浏览器或手填端口。
- 按 Ctrl+C 退出。若异常中断，下一次启动先尝试恢复，或运行 `charon-core/examples/atlas-macos.command --recover` 只做恢复。恢复记录在 /private/var/db/charon-openlife，包含本次添加的地址、开机标识、公开证书和例外，不保存 TLS 私钥、学校密码或 Atlas 密钥。旧版无记录的资源不会自动接管。

[桌面应用](../charon-app/README.md) · [Charon Core](../charon-core/README.md) · [Atlas](../atlas/README.md) · [Olympus](../README.md)
