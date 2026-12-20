# xjtu-charon-core

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

按需组合私有域名匹配、Atlas 目录、DNS 应答和本地 HTTPS 转发。默认只启用内存中的域名匹配，应用决定监听地址、证书、上游和会话的生命周期。

## 在应用中接入

Cargo 包名为 `xjtu-charon-core`，Rust 代码中使用 `charon_core`。从相邻工作区引入时可按需启用特性。

```toml
[dependencies]
xjtu-charon-core = { path = "../xjtu-olympus/charon-core", features = ["atlas", "dns-server", "https"] }
```

## 选择 Cargo 特性

| 特性 | 用途 |
|---|---|
| 默认 | 用 `WebZone` 和 `WebZones` 将主机名匹配到服务名与回环地址 |
| `atlas` | 使用 `AtlasClient` 读取目录快照，支持条件刷新 |
| `dns` | 解析查询报文并生成 DNS 应答 |
| `dns-server` | 包含 `dns`，通过 Tokio 在回环 UDP 端口收发 |
| `proxy` | 根据已注册主机名选择 HTTP 上游，支持自定义转发器 |
| `https` | 包含 `proxy`，校验 TLS SNI 和 HTTP Host 并提供 HTTPS 入口 |

工作区内执行 `cargo test -p xjtu-charon-core --all-features` 可验证这些能力和下面的 Rust 示例。需要接入真实校内服务时参考 [charon-runtime](../charon-runtime/README.md)。只想在本地验证转发时，使用本文的 OpenLife 模拟上游。

## 匹配一个私有域

调用方传入一个域名后缀、一个共享的 IPv4 回环地址，以及当前可用的服务名。创建和查询都只操作内存。

```rust
use charon_core::{Lookup, WebZone};
use std::net::Ipv4Addr;

let address = Ipv4Addr::LOCALHOST;
let zone = WebZone::new("hub.example", address, ["web", "api"])?;
assert_eq!(
    zone.lookup("WEB.hub.example."),
    Lookup::Web { service: "web", address },
);
assert_eq!(zone.lookup("missing.hub.example"), Lookup::UnknownService);
assert_eq!(zone.lookup("other.example"), Lookup::OutsideZone);
# Ok::<(), charon_core::ZoneError>(())
```

查询参数为纯主机名。调用方负责从 HTTP 请求中分离端口。域外名称留给原有解析路径，域内未注册的名称不能按 URL 路径改投其他服务。

每个 `WebZone` 描述一份不可变的服务清单。服务实例的真实 IP、端口、访问通道由后续路由层决定。域名匹配不监听网络、不改系统配置，也不发起登录。

## 多个私有域

`WebZones` 优先匹配最具体的完整域名后缀。子域被单独配置后，其根域和未知服务都不会回退到父域。大小写和末尾根标签点不区分，规范化后重复的域会使整份配置失败。

```rust
use charon_core::{Lookup, WebZone, WebZones};
use std::net::Ipv4Addr;

let address = Ipv4Addr::LOCALHOST;
let zones = WebZones::new([
    WebZone::new("hub.example", address, ["lab", "git"])?,
    WebZone::new("lab.hub.example", address, ["web"])?,
])?;
assert_eq!(zones.lookup("lab.hub.example"), Lookup::UnknownService);
assert_eq!(zones.lookup("web.lab.hub.example"), Lookup::Web { service: "web", address });
# Ok::<(), charon_core::ZoneError>(())
```

## DNS 报文

启用可选的 `dns` 特性后，可以用 `DnsResponder::new(zones, 15)` 创建 A 记录有效期为 15 秒的应答器。`respond` 接收单条 DNS 查询的字节切片，返回可发送的应答字节或 `None`。调用方负责收发和超时。默认构建不引入 DNS 编解码依赖。

| 查询 | 应答 |
|---|---|
| 已注册服务的 A 记录 | 返回所属域的 IPv4 回环地址 |
| 已注册服务的 AAAA 或未提供的记录类型 | NOERROR，答案为空 |
| 私有域根名称 | 提供 SOA，无地址记录 |
| 私有域下未知名称 | NXDOMAIN |
| 域外名称 | REFUSED，不向外部 DNS 转发 |

负应答附带所属域的 SOA，缓存时间设为 0，避免旧的查询失败掩盖刚上线的服务。

## 回环 UDP 监听

启用 `dns-server` 特性后可在 Tokio 运行时中启动服务。端口 0 由系统分配，显式指定的端口被占用时会返回错误。监听器只绑定 `127.0.0.1`，不安装系统解析规则，不申请管理员权限。

```rust
# #[cfg(feature = "dns-server")]
# {
use charon_core::{DnsResponder, DnsServer, WebZone, WebZones};
use std::net::Ipv4Addr;

# tokio::runtime::Builder::new_current_thread().enable_io().build()?.block_on(async {
let zone = WebZone::new("hub.example", Ipv4Addr::LOCALHOST, ["web"])?;
let responder = DnsResponder::new(WebZones::new([zone])?, 15);
let server = DnsServer::bind(0, responder).await?;
let address = server.local_addr();
let (stop, stopped) = tokio::sync::oneshot::channel();
let task = tokio::spawn(server.serve_until(async move {
    let _ = stopped.await;
}));
// 此时可向 address 发送 DNS 查询。等待任务退出后，端口才确定已释放。
let _ = stop.send(());
task.await??;
# Ok::<(), Box<dyn std::error::Error>>(())
# })?;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

示例使用 Tokio 的 `sync` 特性传递停止信号。应用也可以传入其他返回 `()` 的 Future。

## 用本地页面验证 HTTPS 转发

启用 `proxy` 后，`WebProxy` 按已注册的完整域名选择固定的回环 HTTP 上游。
启用 `https` 后，`serve_https` 接受调用方提供的证书和回环监听器。
搭配 `WebProxy` 时，TLS 的 SNI 与 HTTP Host 必须匹配。

```sh
cargo run -p xjtu-charon-core --features dns-server,https --example openlife -- /path/to/index.html
```

示例为 `openlife.hub.xjtu.cn` 启动 DNS、HTTPS 和模拟上游，打印监听地址。
HTML 后可依次指定 DNS 端口、HTTPS 端口及新建的公开 DER 文件路径。默认动态分配端口。
仅提供首页和同目录下可选的 `styles.css`、`assets/launcher-icon.png`、`assets/campus-path.webp`。
请使用公开测试内容，本机其他进程也可访问这些文件。Rust 示例本身不会修改系统设置。

### macOS 本机验收（源码工作区）

运行 `charon-core/examples/openlife-macos.command` 做单次直连自检，使用相邻 XJTU-Launcher 仓库的欢迎页。
默认只在本次请求中验证临时证书，不写钥匙串或代理例外，不打开浏览器。
启动器调用一次 sudo，在 lo0 首选 `127.0.0.2`（/32）。若已分配或其 443 被占用，
从 `127.0.0.3` 至 `127.0.0.254` 未分配的地址中随机选一个，日志打印冲突原因及实际入口。
备用入口也冲突时停止。权限错误不触发换址。每次启动重新优先尝试首选地址。
仅在该地址绑定 443，交给普通用户的 Rust 进程，DNS 返回实际监听地址。
不监听 80，不回退至默认回环的 443。正常清理只移除本次创建的地址。
要求 Wi-Fi、已有的 `/etc/resolver/hub.xjtu.cn` 指向 127.0.0.1:15353、专用地址的 443 和本地 DNS 端口 15353 空闲。

指定 `--interactive` 时，自检通过后可在终端输入 `YES` 继续日常浏览器验收，直接回车退出。
确认继续或显式指定 `--system-integration` 时，启动器还会临时将该进程的
单域名、非 CA、24 小时自签证书加入系统钥匙串并设为 SSL 信任，私钥不落盘。
此信任对本机所有用户生效。仅在有静态系统代理时为 Wi-Fi 补充该完整域名的代理例外。
不配置第三方代理软件，不支持 PAC、TUN 或浏览器自行指定的代理。

看到系统 HTTPS 检查成功后，在日常浏览器访问 `https://openlife.hub.xjtu.cn/`。
切换系统代理后，例外重新生效可能需要几秒。代理软件反复覆盖例外时，启动器会停止。
按 Ctrl+C、正常退出或到达 12 小时限制时，启动器尝试撤销本次例外和证书。
断电或强制杀进程会跳过清理。如遇残留，按终端打印的 SHA256 核对系统钥匙串证书，
并核对 Wi-Fi 的代理例外，只清理本次添加的项目。

## Atlas 服务发现

启用 `atlas` 后，`charon_core::atlas::AtlasClient::fetch` 按分组获取健康 HTTP(S) 实例。
传入上一次的 ETag 时，304 返回 `Ok(None)`。客户端自动使用协议常量发送固定识别头 `X-XJTU-Atlas-Secret: X-XJTU-Atlas-Secret`。该标记仅用于请求筛选，不能证明调用者身份。客户端不跟随重定向。
`DnsResponder::live` 在查询时读取调用方提供的快照。
`WebProxy::with_forwarder` 校验域名及 SNI 后将请求交给异步处理器。
调用方负责端点范围、快照过期和通道选择。工作区的 charon-runtime 展示了接入方式。
