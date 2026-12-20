# charon-runtime · Atlas 联调

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

[charon-core](../charon-core/README.md) 提供可单独打包的 Atlas 客户端、DNS 和 HTTP/TLS 入口。
这个工作区程序将它们连接到 [xjtu-login-core](../xjtu-login-core/README.md)。

## 准备配置

命令行验收程序自动添加固定的 Atlas 识别头，从当前用户的
`~/.config/xjtu-olympus/charon.toml` 读取 atlas_url、group、
dns_zone、username 和 password。不要将此文件放入仓库。
当前验收面向 atlas.xjtu-launcher.cn 和 hub.xjtu.cn。

## 先检查真实服务

从仓库根目录执行以下命令。

```sh
cargo run -p charon-runtime -- --check
```

程序通过随机回环端口请求实际网页，使用测试客户端单独验证本次证书，不修改系统设置。会联系 Atlas 和校园服务，必要时登录 WebVPN。

## macOS 应用内接入

日常使用请启动 [Charon 桌面应用](../charon-app/README.md)，登录后在概览点击「启动接入」。系统弹窗处理本次网络及证书授权，无需打开终端。账号保存在用户配置目录的明文文件中，仅在勾选「记住账号和密码」并登录成功后写入。证书信任独立于账号存储。

## 旧版命令行联调与恢复

- 在 macOS 上运行 `charon-core/examples/atlas-macos.command`。先退出旧模拟服务。脚本依赖已有的分域配置和 Wi-Fi，要求一次 sudo。先自检，再在终端输入 yes，才会添加临时 SSL 信任和这次列出的精确域名代理例外。
- 访问 https://welcome.hub.xjtu.cn/ 、https://chat.hub.xjtu.cn/ 和 https://openlife.hub.xjtu.cn/ 。不需要独立浏览器或手填端口。
- 按 Ctrl+C 退出。若异常中断，下一次启动先尝试恢复，或运行 `charon-core/examples/atlas-macos.command --recover` 只做恢复。恢复记录在 /private/var/db/charon-openlife，包含本次添加的地址、开机标识、公开证书和例外，不保存 TLS 私钥或学校密码。旧版无记录的资源不会自动接管。

## 路由与限制

Atlas 目录按 TTL 的一半刷新，最长间隔 30 秒。304 延长有效期，网络失败只在原有效期内保留上次结果。
DNS 和请求转发均读取当前快照。服务下线后 DNS 停止返回地址，仍缓存地址的请求会收到 503。
首次启动时的健康服务决定证书和系统例外范围。增加新域名须重新启动并确认。
仅选择上述三个名字以及 10.0.0.0/8 中的 HTTP(S) 实例。同名实例按目录稳定排序选第一个，不重放写请求。
仅在 Atlas 明确建议直连时直连，其他情况通过登录库的 WebVPN 通道。浏览器和认证通道不透传 Cookie 或 Authorization。
目前针对三个页面处理已知 WebVPN HTML 包装，限制 HTML 和请求体为 8 MiB。未提供 WebSocket 或通用 TCP 代理。

[Atlas](../atlas/README.md) · [工作区](../README.md)

## 请求日志

运行时记录通过 Host 和 SNI 校验的请求，按响应流结束时间入队。记录开始时间、请求方法、
服务域名、已知路径模板、本地入口、选定通道、网关、Atlas 目标 IP 和端口、HTTP 状态、
耗时、响应字节数和固定分类的错误。目标是选定的服务实例，不代表已连接成功。
不保存原始查询参数、请求头、请求体、响应正文和账号。日志仍包含内部网络地址，请勿公开分享。

`charon_runtime::logs::Logs` 提供最近 2000 条记录的概览、筛选、详情和清理。
后台写入 JSONL，每个文件上限 4 MiB，保留 3 份备份。存储不可用时退回内存，
队列拥堵时记录写入丢失计数。macOS 目录为 `~/Library/Logs/Charon`，
Windows 为 `%LOCALAPPDATA%\Charon\Logs`，Linux 为 `$XDG_STATE_HOME/charon/logs`
（默认 `~/.local/state/charon/logs`）。`--check` 仅用内存并在退出时打印简报。
