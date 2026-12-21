## 0.1.5

- 修复直连和 WebVPN 转发时浏览器无法复用公开静态资源的问题。脚本、样式、字体、图片和静态二进制文件按站点明确指定的有效期缓存，支持 ETag 和 304 重新验证。
- HTML、JSON、设置 Cookie 的响应及未明确允许缓存的内容仍禁止存储。站点应仅为各账号共用的文件设置公开缓存。
- Mac 首次安装使用 DMG。应用仅有临时签名，未经 Apple 公证。
- [阿里云下载 Windows 安装包](https://xjtu-launcher.cn/download/v0.1.5/Charon-Windows-x64-Setup.exe)

登录校园账号即可连接默认 Atlas，无需填写服务密钥。在「概览」点击「启动接入」，授权后用日常浏览器打开 [OpenLife](https://openlife.hub.xjtu.cn/)。可以从菜单栏或托盘恢复服务模式下的窗口。

| 系统 | 下载文件 |
| --- | --- |
| Windows x64 | `Charon-Windows-x64-Setup.exe`，退出旧版后双击安装，需要 WebView2 和 Windows PowerShell 5.1 |
| Mac · Apple 芯片 | `Charon-aarch64-apple-darwin.dmg` |
| Mac · Intel 芯片 | `Charon-x86_64-apple-darwin.dmg` |
| Linux x64 | `Charon-x86_64-unknown-linux-gnu.tar.gz`，需要 WebKitGTK 4.1。当前支持登录、站点检测、日志和托盘，暂不支持系统浏览器接入 |

Windows 安装包未签名。Mac 请打开 DMG，将 Charon 拖到「应用程序」后启动。当前仅有临时签名，未经 Apple 公证，首次打开可能被拦截。请先核对下载来源和校验值，参阅 [Apple 的安全提示](https://support.apple.com/zh-cn/102445)。浏览器接入需要系统 Python 3。文件校验值见 `SHA256SUMS.txt`。

启用浏览器接入后，Charon 为整个 `hub.xjtu.cn` 设置分域解析、临时通配站点证书信任和代理例外。服务名从 Atlas 动态获取，上线、端口变更和下线无需重启或重复授权。只转发已注册的健康校园网 HTTP(S) 服务。停止接入或退出时撤销。勾选「记住账号和密码」会明文保存凭据，请勿在共享设备上勾选。

Beta 用户需要手动安装本版。之后 Windows 和 macOS 正式版在窗口可见时每 6 小时最多检查一次更新，确认后校验更新包签名及版本，再停止接入并安装。Linux 仍需手动更新。首次安装请选择上表文件，Mac 的 .app.tar.gz和 .sig 文件供应用内更新使用。

目录由桌面会话共享，3 小时到期、域名缺失、连接故障或手动重新检测时刷新。客户端根据本机网络选择直连或 WebVPN。
