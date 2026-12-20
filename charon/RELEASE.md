登录校园账号即可连接默认 Atlas，无需填写服务密钥。在「概览」点击「启动接入」，授权后用日常浏览器打开 [OpenLife](https://openlife.hub.xjtu.cn/)。可以从菜单栏或托盘恢复服务模式下的窗口。

| 系统 | 下载文件 |
| --- | --- |
| Windows x64 | `Charon-Windows-x64-Setup.exe`，退出旧版后双击安装，需要 WebView2 和 Windows PowerShell 5.1 |
| Mac · Apple 芯片 | `Charon-aarch64-apple-darwin.zip` |
| Mac · Intel 芯片 | `Charon-x86_64-apple-darwin.zip` |
| Linux x64 | `Charon-x86_64-unknown-linux-gnu.tar.gz`，需要 WebKitGTK 4.1。当前支持登录、站点检测、日志和托盘，暂不支持系统浏览器接入 |

Windows 安装包未签名。Mac 使用本地签名，未公证，接入需要系统 Python 3。文件校验值见 `SHA256SUMS.txt`。

启用浏览器接入后，Charon 为整个 `hub.xjtu.cn` 设置分域解析、临时通配站点证书信任和代理例外。服务名从 Atlas 动态获取，上线、端口变更和下线无需重启或重复授权。只转发已注册的健康校园网 HTTP(S) 服务。停止接入或退出时撤销。勾选「记住账号和密码」会明文保存凭据，请勿在共享设备上勾选。
