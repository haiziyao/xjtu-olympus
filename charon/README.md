# Charon · 卡戎

[下载安装](https://github.com/haiziyao/xjtu-olympus/releases/tag/charon-v0.1.5) · [首次接入与问题排查](app/README.md) · [架构说明](../docs/04-charon-design.md)

日常使用从 **[app](app/)** 开始。登录校园账号后，Charon 自动查询 Atlas。点击「启动接入」后，在常用浏览器中访问 [OpenLife](https://openlife.hub.xjtu.cn/)。Windows 和 macOS 支持系统接入，Linux 目前支持应用内检测与托盘。

## 从哪里改

| 目录 | Cargo 包 | 职责 |
|---|---|---|
| [app](app/) | `charon-app` | Tauri 桌面端、Vue 界面、校园登录、系统接入、日志、安装和更新 |
| [mobile](mobile/) | `charon-mobile` | 移动端共用的登录会话、站点目录、应用内转发和版本检查 |
| [transport](transport/) | `xjtu-charon-transport` | 桌面与移动端共用的选路、会话转发与 WebVPN 页面处理 |
| [core](core/) | `xjtu-charon-core` | 可独立使用的 Rust 库，提供域名匹配、Atlas 客户端、DNS 和 HTTP(S) 转发 |

修改浏览器接入或目录刷新，先看[桌面运行机制](app/RUNTIME.md)。只需要嵌入私有域名解析与转发时，参考 [Core 示例](core/README.md)。Core 无需构建桌面端。

## 本地验证

从 Olympus 仓库根目录执行。桌面端的系统依赖和打包步骤见[构建说明](app/README.md#从源码构建)。

```sh
cargo test --locked -p xjtu-charon-core --all-features
npm ci --prefix charon/app/ui
npm run build --prefix charon/app/ui
cargo test --locked -p charon-app
```

[桌面构建工作流](../.github/workflows/charon-desktop.yml) 在托管 Windows 和 macOS 上验证系统接入与清理。发布步骤见[工作区说明](../README.md#开发与发布)。
