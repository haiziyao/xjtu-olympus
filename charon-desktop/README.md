# Charon Desktop（旧版 Slint）

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

日常使用请打开 [Charon 桌面应用](../charon-app/README.md)。本目录保留 Slint 客户端，供独立调试登录、站点检测和日志。命令行工具附带的 `charon-gui` 则属于 [Charon CLI](../charon/README.md)。

## 运行 Slint 客户端

从仓库根目录执行。需要支持 Rust 2024 的工具链和平台图形依赖。

- `cargo run -p charon-desktop` 打开登录页。手动输入校园账号，不自动读取配置中的登录凭据。需要短信、验证码或身份选择时会显示提示，尚未实现交互挑战。
- `cargo run -p charon-desktop -- --preview` 在独立的演示模式查看样例请求，预览数据不写入真实日志。设置页可切回登录。
- `bash charon-desktop/scripts/package-macos.sh debug` 生成 `target/desktop/Charon.app`。本机 ad-hoc 签名仅供开发测试。[Charon Desktop 工作流](../.github/workflows/charon-desktop.yml) 构建的是 Tauri 桌面应用。

## 连接与日志

登录通过 [Login Core](../xjtu-login-core/README.md) 建立 WebVPN 会话。成功后清除上下文保存的密码。概览页通过 [DesktopSession](../charon-runtime/src/desktop.rs) 检测三个站点的首页和只读 API。关闭应用会结束桌面会话。

桌面端不自动创建系统 DNS 规则、申请提权或安装证书。浏览器接入仍需单独运行 [macOS 监督脚本](../charon-core/examples/atlas-macos.command)，其凭据和生命周期与桌面登录分离。仅能读取开启结构化归档的运行时产生的浏览器日志。退出桌面账号不会停止该服务。

请求日志页支持按域名、IP、路径、通道和错误筛选，点击行显示详情并可复制。每 2 秒读取一次本机日志，最近 2,000 条按请求时间展示。桌面服务检测使用日志根目录下的 Checks 子目录，与浏览器转发分开写入。日志属于当前操作系统用户，不按校园账号区分，含内网目标地址。导出为 Exports 目录下的 JSONL，清理需再次确认，不会删除已导出的文件。

## 设置与最小化

- 左下角「最小化」将窗口收进 Dock 或任务栏，保留桌面会话和日志刷新。关闭主窗口仍会退出应用。
- Slint 界面只读显示默认 Atlas 地址。实际检测由共享运行时读取桌面端地址设置，使用 `prod` 组和 `hub.xjtu.cn`。
- 开机自启动和自动登录默认都关闭。自启动在当前用户登录系统后运行当前程序路径，使用 macOS LaunchAgent、Windows HKCU Run 或 Linux XDG Autostart。移动应用前先关掉自启动，移到新位置后再开启。不会自动运行浏览器接入脚本。
- 登录页默认勾选「记住账号和密码」。认证成功后，凭据以明文保存在用户配置目录的 `charon-account.toml` 中。下次启动时只填充账号和密码。取消勾选并成功登录，或主动退出账号，会清除已保存的凭据。关闭窗口会保留选择。
- 设置页可以直接验证并保存当前账号的密码。已有凭据时，自动登录开关直接生效。没有凭据时，开启后需在同页保存。关闭自动登录仍会保留已保存的凭据。启动时仅尝试一次，失败后停用自动登录。两项启动设置都开启时，随系统启动并登录成功后自动最小化。
- 演示模式不读取系统凭据，两个开关均禁用。
