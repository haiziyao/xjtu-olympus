# Charon 桌面应用

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

Charon 让你在常用浏览器里打开校内服务。以 OpenLife 为例，在校内和校外都使用 `https://openlife.hub.xjtu.cn/`，由 Charon 根据本机网络选择直连或学校 WebVPN。

**[第一次接入](#第一次接入) · [排查连接问题](#排查连接问题) · [账号与配置](#账号与配置) · [从源码构建](#从源码构建)**

## 第一次接入

[Charon 发布页](https://github.com/haiziyao/xjtu-olympus/releases) 列出了可下载的版本。下表也包含本地构建产物，请按实际文件选择启动方式。

| 文件 | 打开方式 |
|---|---|
| `Charon-Windows-x64-Setup.exe` | 安装到当前用户的 Windows 环境，从开始菜单打开 Charon。 |
| `Charon-*-apple-darwin.dmg` | Apple 芯片选择 aarch64，Intel 选择 x86_64。打开 DMG，将 Charon 拖到「应用程序」后启动。 |
| `Charon-x86_64-unknown-linux-gnu.tar.gz` | 解压后运行 charon-app。 |

下面的步骤适用于当前源码构建的桌面端。

1. **登录**　输入校园账号和密码。勾选「记住账号和密码」会在登录成功后将密码以明文写入本机。共用电脑请取消勾选。
2. **连接目录**　登录后自动连接 `https://atlas.xjtu-launcher.cn`。保留默认地址时无需填写服务密钥。
3. **检测站点**　回到「概览」，点击「重新检测」。查看目标站点是否有可用实例，以及根路径是否可达。这一步只检查应用自身的连接。
4. **接入浏览器**　在 macOS 或 Windows 点击「启动接入」。核对系统授权提示里的域名和临时设置。看到「浏览器已接入」后，打开下方已通过检测的站点。
5. **核对访问**　打开「请求日志」，按域名查找刚才的请求，检查通道、HTTP 状态和耗时。

| 站点 | 浏览器地址 |
|---|---|
| Welcome | <https://welcome.hub.xjtu.cn/> |
| Chat | <https://chat.hub.xjtu.cn/> |
| OpenLife | <https://openlife.hub.xjtu.cn/> |

表中是示例。服务名直接来自 Atlas。例如新注册的 `blog` 对应 `https://blog.hub.xjtu.cn/`。接入期间自动更新，新增、切换端口和下线均无需重启或再次授权。

## 保持连接与退出

- **进入服务模式** 会隐藏窗口并保留进程。通过菜单栏或托盘中的「显示 Charon」返回。
- **停止接入** 会撤销本次创建的系统配置，保留桌面登录。切换 Atlas 地址前先停止接入。
- **退出登录** 会停止接入并清除保存的校园账号。**退出 Charon** 会结束进程，已选择记住的账号仍保留。
- 在「设置 → 账号与启动」分别控制开机自启动和自动登录。自动登录需要已保存的凭据。随系统启动并登录成功后进入服务模式，浏览器接入仍需手动授权。

## 平台与权限

| 平台 | 运行条件与接入范围 |
|---|---|
| macOS | 使用 `/usr/bin/python3` 和系统工具。临时配置 `hub.xjtu.cn` 分域解析、独立回环地址的 HTTPS 入口、站点证书信任及必要的 Wi-Fi 代理例外。 |
| Windows x64 | 需要 WebView2 Runtime 和 Windows PowerShell 5.1。通过 PowerShell 请求管理员授权，为整个 `hub.xjtu.cn` 配置 NRPT 后缀规则、站点证书信任及当前用户的代理例外。 |
| Linux x64 | 支持登录、检测、查看日志和托盘。暂不支持系统浏览器接入。 |

一次授权覆盖 `*.hub.xjtu.cn`，未注册域名不会转发。系统接入期间，站点证书信任会影响这台电脑上的其他用户。私钥保留在应用进程中。macOS 接入最长持续 12 小时。取消授权后不会自动重试。异常中断后，下次手动启动接入时会检查恢复记录。

## 软件更新

在「设置 → 软件更新」查看当前版本和上次检查时间，或点击「检查更新」。Windows 和 macOS 正式版默认在窗口可见时每 6 小时检查一次。0.1.3 起默认从阿里云 OSS 检查和下载更新。清单请求失败时回退 GitHub Releases，下载失败时仅允许使用另一渠道中版本和签名均一致的安装包。关闭自动检查后仍可手动检查。下载和安装前会先请求确认，签名和版本验证通过后才会停止浏览器接入。Linux 请通过「版本记录」手动下载。

## 排查连接问题

| 现象 | 建议检查 |
|---|---|
| 登录提示验证码、二次验证或身份选择 | 当前桌面登录只显示挑战提示，尚不能在窗口里完成这些验证。 |
| 登录成功，目录加载失败 | 检查 Atlas 地址、网络和目录服务状态。 |
| 管理员能看到节点，桌面端找不到站点 | 桌面端查询 `prod` 组。请核对上报分组、服务名、健康状态和地址范围，详见[运行时](RUNTIME.md#哪些站点能接入)。 |
| Windows 提示已有分域规则 | 启动接入时会自动检查旧版标识、域名、回环地址和监听进程。通配地址监听或无关 DNS 程序不会被当成旧版 Charon。仅当另一 Charon 确实在旧地址监听时才需退出该会话。其他软件或组策略设置的 NRPT 规则会保留，请勿批量清空。 |
| 检测成功，浏览器打不开 | 确认概览显示「浏览器已接入」。如果请求日志里没有该域名，检查浏览器安全 DNS、系统代理、PAC、TUN 或企业策略是否接管了请求。 |
| 新上线的站点仍不能访问 | 在概览点击「重新检测」，核对 Atlas 上的服务名、协议、分组和健康状态。若浏览器缓存了之前的失败解析，稍后再试。 |
| 只能看到最近的请求 | 「清空视图」只隐藏此前记录。在「请求日志 → 查看归档」查历史。「设置 → 日志管理」中的删除操作会删除日志文件和备份。 |

## 账号与配置

macOS 和 Linux 的配置目录为 `~/.config/xjtu-olympus/`，Windows 为 `%USERPROFILE%\.config\xjtu-olympus\`。以下文件可能含有明文密码或密钥，请勿提交、同步或附在问题报告中。

| 文件 | 用途 |
|---|---|
| `charon-account.toml` | 保存校园账号、密码和自动登录选择。取消记住并保存后清除账号密码。 |
| `desktop-atlas.toml` | 自定义 HTTPS 地址。使用「恢复默认地址」后还需点击「保存配置」。 |
| `desktop-default-atlas.toml` | 旧版配置，当前桌面端不读取。 |
| `charon.toml` | 历史命令行配置，桌面端不读取。 |

在「设置 → Atlas 服务」保存自定义 HTTPS 地址。地址不能带账号、查询参数或片段。恢复默认并保存后，应用会移除地址覆盖，直接使用内置地址。macOS 和 Linux 上的桌面凭据文件应仅允许本人读写（`0600`）。

## 从源码构建

桌面端使用 Tauri 2、Vue 3、TypeScript 和 Rust。使用现成构建包可直接启动应用。各平台的构建目标与依赖见 [Charon Desktop 工作流](../../.github/workflows/charon-desktop.yml)。

macOS 需要 Rust、Node.js、npm 和 Xcode 命令行工具。从仓库根目录运行以下命令，脚本会构建前端并生成本机临时签名的应用。

```sh
bash charon/app/scripts/package-macos.sh debug
open target/desktop/Charon.app
```

在 Windows、Linux 上构建，或在任一平台单独运行 Rust 测试前，先生成 Tauri 所需的前端资源。

```sh
npm ci --prefix charon/app/ui
npm run build --prefix charon/app/ui
cargo test -p charon-app
```

### Windows x64

在安装了 MSVC 构建工具和 Rust Windows x64 工具链的环境中，从仓库根目录运行 PowerShell。先编译程序，再运行[打包脚本](scripts/package-windows.ps1)生成当前用户安装包。

```powershell
cargo build --release -p charon-app --bin charon-app --target x86_64-pc-windows-msvc
.\charon\app\scripts\package-windows.ps1 -Profile release
```

安装包位于 `dist/Charon-Windows-x64-Setup.exe`。安装应用和启动浏览器接入是分开的操作，后者会请求管理员授权。

### Linux x64

按[工作流中的 Linux 依赖清单](../../.github/workflows/charon-desktop.yml)准备 GTK、WebKitGTK 和托盘支持库。在 Linux x64 主机执行 `cargo build --release -p charon-app --bin charon-app`，启动 `target/release/charon-app`。

[Olympus](../../README.md) · [运行时与日志](RUNTIME.md) · [客户端架构](../../docs/04-charon-design.md)
