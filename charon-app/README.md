# Charon 桌面应用

正式入口为 Tauri 2、Vue 3、TypeScript 和 Rust。macOS 构建脚本可直接执行 `bash charon-app/scripts/package-macos.sh debug`，生成 `target/desktop/Charon.app`。本地测试包为 ad-hoc 签名。用户启动应用不需要终端、Node 或 Cargo。构建需先安装 Rust、Node 和 Xcode 命令行工具。单独运行 Rust 构建或测试前先执行 `npm ci --prefix charon-app/ui` 和 `npm run build --prefix charon-app/ui`。

## 账号和配置

配置目录为当前用户的 `.config/xjtu-olympus`（Windows 从 USERPROFILE 起算）。

- 选择「记住账号和密码」后，成功登录才写入 `charon-account.toml`。这是明文文件，包含账号、密码和自动登录选择。Mac 与 Linux 权限为 0600，Windows 使用个人配置目录继承的权限。不要同步、分享或提交该文件。取消记住并保存会清除文件里的账号、密码，退出登录会删除该文件。不会自动读取或删除旧钥匙串条目。
- 默认 Atlas 优先使用设置中保存的服务密钥（desktop-default-atlas.toml），未保存时读取已有 `charon.toml` 的 atlas_secret、group、dns_zone 和可选 atlas_url。应用不会使用其中的 CLI 登录密码。设置中的自定义 HTTPS 地址和独立密钥保存到 `desktop-atlas.toml`，也是本地明文配置。恢复默认只删除覆盖文件。
- 自启动和自动登录互相独立。开机时自动登录成功会进入服务模式，不会自动请求管理员权限。

## 浏览器接入

概览展示 Atlas 注册信息。重新检测由登录会话通过临时回环端口访问 Welcome、OpenLife、Chat 的网页和只读 API。仅这三个站点获准进入系统接入范围。检测通过不代表浏览器已接入。

macOS 手动点击「启动接入」会请求一次管理员授权。辅助代码内嵌在应用中，依赖本机 /usr/bin/python3 和系统工具。它临时配置独立的 127.0.0.2:443（冲突时尝试一个随机备用地址）、hub.xjtu.cn 的分域解析、限定站点的系统级临时 SSL 证书信任和必要的 Wi-Fi 代理例外。应用以普通用户身份持有登录会话、私钥和转发逻辑，监听 127.0.0.1:15353。系统 HTTPS 自检通过后才显示已接入。授权取消不会自动重试。

「进入服务模式」隐藏窗口并保留进程。通过菜单栏或托盘图标恢复。停止接入、退出登录或退出应用时清理会话创建的资源，原有分域配置不删除。异常中断后下次手动启动会先检查恢复记录。临时接入最长 12 小时。Linux 支持桌面端及托盘，尚未提供原生系统接入。

清空视图只修改当前界面的时间分界，归档不变。浏览器和探测各保留最近 2000 条供界面和统计查询，每类落盘文件 4 MiB，最多另存三份备份。删除归档需要二次确认。归档按本机操作系统用户共享。

## Windows x64 验收

在 GitHub Actions 的 Charon Desktop 构建页下载 Windows x64 产物，解压后打开 `charon-app.exe`。需要 WebView2 Runtime 和 Windows PowerShell 5.1。首次登录后，若没有旧配置，在设置的 Atlas 服务发现中填写服务密钥并保存。构建产物不含生产密钥、账号或密码。

1. 在概览页检测服务，确认 Atlas 返回受支持的站点。点击「启动接入」后仅请求一次管理员授权。授权窗口的程序名为 Windows PowerShell。取消后不会重试。
2. 在日常浏览器访问 <https://openlife.hub.xjtu.cn/>，查看日志中记录的直连或 WebVPN 路线。验证普通网站仍然走原有网络。进入服务模式后从托盘恢复窗口。
3. 点击「停止接入」或退出。清理完成后，临时 NRPT 规则、证书和本次新增的代理例外应消失。系统意外关机后，下次手动授权启动会根据恢复记录清理。

应用优先绑定 `127.0.0.2` 的 UDP 53 和 TCP 443，冲突时尝试其他独立回环 IP。只为本次 Atlas 返回的 Welcome、Chat 和 OpenLife 站点写入精确域名规则。NRPT 与临时非 CA 站点证书信任在接入期间对本机所有用户生效，私钥保留在应用进程内。手动系统代理例外只修改当前用户。自定义 PAC、浏览器强制安全 DNS、TUN 和企业组策略可能影响接入，自检不通过会尝试回滚。日志目录为 `%LOCALAPPDATA%\Charon\Logs`。
