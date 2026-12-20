# Charon CLI · 路由与本地网络诊断

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

`charon` 用于查询 Atlas 路由、检查 WebVPN 地址、启动本地代理和管理分域解析。日常浏览器接入请使用 [Charon 桌面应用](../charon-app/README.md)。

接入新的 Rust 应用请看 [charon-core](../charon-core/README.md)。要联调 Atlas 上的 Welcome、Chat 和 OpenLife 页面，使用 [charon-runtime](../charon-runtime/README.md) 的 `--check`。

## 从命令行开始

在仓库根目录执行。所有命令都明确指定二进制，避免在 CLI 与 GUI 之间选错。

```sh
cargo run -p charon --bin charon -- --help
cargo run -p charon --bin charon -- request --help
cargo run -p charon --bin charon -- daemon --help
```

默认配置位于 Unix 的 `~/.config/xjtu-olympus/charon.toml` 或 Windows 的 `%APPDATA%\xjtu-olympus\charon.toml`。`--config` 可指定其他文件。首次使用可生成一个独立模板，已有同名文件时跳过生成。

```sh
test -e charon.local.toml || cargo run -p charon --bin charon -- init-config --output charon.local.toml
```

## 只读检查本机环境

```sh
cargo run -p charon --bin charon -- dns preflight
cargo run -p charon --bin charon -- dns status
```

`preflight` 检查已有接入记录和平台支持的冲突项。它不会提权、发起网络请求或修改系统配置。若发现未清理的接入记录，先用 `status` 确认所属进程。检查通过后还需分别验证目录、目标服务和浏览器访问。

## 查询一项已注册的服务

先确认 `atlas_url` 指向节点上报的 Atlas。CLI 自动发送协议默认识别头，路由查询无需校园账号。第一条命令查找 [Hermes 示例](../hermes/hermes.example.toml) 的测试服务，第二条查询桌面端使用的分组。

```sh
cargo run -p charon --bin charon -- --config charon.local.toml route community-api --group test
cargo run -p charon --bin charon -- --config charon.local.toml route welcome --group prod
```

查询成功时，核对访问建议、实例地址和端口。没有实例时先检查分组、服务名和健康状态。使用 `--group` 可以覆盖文件里的分组，CLI 默认值为 `prod`，Hermes 模板使用 `test`。

`--atlas` 和 `--atlas-secret` 优先于 `CHARON_ATLAS_URL`、`CHARON_ATLAS_SECRET` 环境变量，最后读取文件。避免在命令行历史、截图和问题报告中留下密钥、密码或 Cookie。

## 按任务选择命令

| 子命令 | 用途 |
|---|---|
| `route` | 查看 Atlas 建议、候选实例和网关地址。先检查该组是否有健康实例 |
| `vpn-url` | 转换业务 URL，`--decode` 还原网关 URL。不要粘贴含票据的回调地址 |
| `request` | 发起实际请求。`auto` 接受服务名及可选路径，`direct` 和 `webvpn` 接受完整 URL |
| `daemon` | 启动本地 DNS 和 HTTP 入口。先确认监听地址、端口和系统通道选项 |
| `dns status` | 检查局部解析状态。`install` 与 `cleanup` 会修改系统配置 |
| `service print-systemd` | 输出供审阅的服务模板 |

## 可选 Slint 界面与测试

```sh
cargo run -p charon --features gui --bin charon-gui
cargo test -p charon
```

默认构建不包含 GUI。调试时避免让多个进程同时管理同一私有域、端口或系统代理。CLI 的访问策略由本包实现，学校站点的自动选路见 [Login Core](../xjtu-login-core/README.md)。

[工作区](../README.md) · [Atlas](../atlas/README.md)
