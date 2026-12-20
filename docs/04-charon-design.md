# Charon 客户端架构

[桌面应用](../charon/app/README.md) 提供登录、目录、服务检测、浏览器接入和日志界面。日常使用从这里开始。Rust 应用可以单独使用 [Charon Core](../charon/core/README.md)。

## 依赖关系

箭头从调用方指向依赖项。

```mermaid
flowchart TD
    App["charon-app · Tauri"] --> Runtime["charon-runtime"]
    Legacy["charon-desktop · Slint"] --> Runtime
    Runtime --> Core["xjtu-charon-core"]
    Runtime --> Login["xjtu-login-core"]
```

| 组件 | 责任 |
|---|---|
| [Charon Core](../charon/core/README.md) | 域名匹配、Atlas 客户端、DNS 应答和本地 HTTP/TLS 入口。宿主决定启用哪些特性。 |
| [Login Core](../xjtu-login-core/README.md) | 管理账号、认证和各通道会话，可独立用于校园应用。 |
| [Charon Runtime](../charon/runtime/README.md) | 组合两个库，管理目录快照、登录会话、转发策略与访问日志。 |
| [Charon CLI](../charon/cli/README.md) | 独立的命令行工具，供路由查询、网络诊断与代理调试使用。 |

## 从检测到接入

1. 桌面端通过 [DesktopSession](../charon/runtime/src/desktop.rs) 建立会话。服务目录使用 Atlas 配置，校园认证使用用户本次提供的账号。
2. 检测通过临时回环端口访问实际页面。检测成功只表示应用能取得服务响应，普通浏览器仍沿用原有网络设置。
3. 用户启动接入后，受支持的平台请求系统授权。系统自检通过后，浏览器才能通过已批准的服务域名访问本地 HTTPS 入口。
4. 停止接入、退出登录或退出应用时，客户端清理本次创建的系统资源。进入服务模式会保留进程和连接。

## 目录与请求

[目录](../charon/runtime/src/directory.rs) 从 Atlas 服务名生成 `<服务名>.hub.xjtu.cn`，筛选健康 HTTP(S) 实例和 `10.0.0.0/8` 范围内的地址。每次更新重建 DNS 和转发快照。新增服务复用同一次授权和通配证书。刷新失败时，旧快照最多沿用至租期结束。

[转发层](../charon/runtime/src/transport.rs) 根据当前快照选择实例。由 Login Core 在本机判断网络可达性，选择直连或 WebVPN。浏览器的 Cookie 和 Authorization 不直接传入校园认证通道。客户端不会因一次写入失败而自动换路重放。

## 排查顺序

| 现象 | 检查位置 |
|---|---|
| 目录中没有站点 | 核对 Atlas 地址、分组、服务名与 Hermes 上报的健康状态。 |
| 目录有站点，检测失败 | 查看探测日志中的路线、目标、状态和错误分类，核对校园会话是否可用。 |
| 检测通过，浏览器打不开 | 确认系统接入已启动且自检通过，再检查平台支持、代理例外和浏览器 DNS 设置。 |
| 访问返回 503 | 检查实例是否已下线、目录是否已过期。浏览器可能仍缓存本地地址。 |

平台权限、凭据保存与退出行为见 [桌面应用](../charon/app/README.md)，命令行检查与日志位置见 [运行时](../charon/runtime/README.md)。
