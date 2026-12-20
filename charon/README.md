# Charon · 卡戎

[下载安装](https://github.com/haiziyao/xjtu-olympus/releases/tag/charon-v0.1.0) · [首次接入与问题排查](app/README.md) · [架构说明](../docs/04-charon-design.md)

日常使用从 **[app](app/)** 开始。登录校园账号后，Charon 自动查询 Atlas。点击「启动接入」后，在常用浏览器中访问 [OpenLife](https://openlife.hub.xjtu.cn/)。Windows 和 macOS 支持系统接入，Linux 目前支持应用内检测与托盘。

| 目录 | 维护范围 |
|---|---|
| [app](app/) | 正式桌面端，含 Vue 界面、Tauri 入口和安装脚本 |
| [runtime](runtime/) | 登录会话、目录刷新、日志、系统接入和退出恢复 |
| [core](core/) | 域名匹配、DNS 应答、路由与 HTTPS 转发 |
| [shared](shared/) | 两代桌面端共用的账号保存和自启动逻辑 |
| [cli](cli/) | 独立的路由检查和诊断工具 |
| [slint](slint/) | 旧版桌面端，保留供兼容维护 |

Cargo 包名保持不变。请在仓库根目录执行构建命令。
