# Charon 桌面运行机制

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

[桌面应用](README.md) 的二进制入口是 [main.rs](src/main.rs)，同一 Cargo 包内的 [lib.rs](src/lib.rs) 组合 [Charon Core](../core/README.md) 与 [Login Core](../../xjtu-login-core/README.md)。启动应用即可使用，无需单独启动代理进程。

## 哪些站点能接入

[服务目录](src/desktop/catalog.rs) 读取 Atlas 的 `prod` 组，每个合法服务名对应 `<服务名>.hub.xjtu.cn`。只有健康的 HTTP(S) 实例、地址在 `10.0.0.0/8` 内且端口非零时才会加入路由。同名服务按目录顺序取首个符合条件的实例。

[桌面检测](src/desktop.rs) 用临时回环端口请求各服务根路径，最多并发四个。200 至 399 以及 401、403、404、405 都表示服务可达。检测不会更改系统设置。要验证浏览器路径，请启动接入后用常用浏览器访问站点，再核对请求日志。

## 目录刷新与路由

[目录](src/directory.rs) 按登录会话保存在内存中。概览、DNS 与 HTTPS 转发共用快照。

| 场景 | 行为 |
|---|---|
| 首次加载、上次成功刷新满 3 小时 | 请求 Atlas。收到 304 时续用已有快照 |
| 已知站点正常访问 | 直接查内存，不请求 Atlas |
| 未知服务名、上游连接失败或超时 | 触发刷新。并发请求合并，自动刷新冷却 30 秒，同一缺失域名负缓存 60 秒 |
| 概览中点击「重新检测」 | 主动刷新并检测各站点，可绕过自动刷新冷却 |
| 刷新失败 | 逐步延长重试间隔，最长 30 分钟。旧快照满 24 小时后停止转发 |

新增站点复用现有分域规则和证书，无需重新授权。刷新确认下线后，DNS 返回 NXDOMAIN。即使浏览器仍缓存回环地址，HTTPS 入口也会拒绝已经移除的域名并返回 421。

[通道选择](../transport/src/channel.rs) 以 Atlas 端点（IP、端口、协议）为单位。不借用考勤站点或目录请求判断网络。首次无正文 GET/HEAD 直接访问目标，等待响应头最多 1.5 秒；同端点并发请求等待首次决定，不共享响应。近 30 秒有直连响应时沿用正常的 30 秒响应头时限。直连传输失败后该端点冷却 30 秒，期间直接走 WebVPN。收到 HTTP 错误响应（包括 502）不触发换路。每 5 秒至多采样一次本机出口地址，变化时清除端点历史和 Core 通道偏好，保留登录会话。

[转发层](../transport/src/lib.rs) 分离浏览器与校园认证通道的 Cookie 和 Authorization。只有无请求体的 GET、HEAD 在直连故障时允许换路重试一次。请求体与需要还原的 HTML 上限均为 8 MiB。

### 浏览器缓存

直连和 WebVPN 使用相同的缓存规则。站点可为带版本号的静态资源返回 `Cache-Control: public, max-age=31536000, immutable`。Charon 将 `public` 改为 `private`，保留有效期、Age、ETag、Last-Modified 和 Vary，允许浏览器复用资源和发起条件请求。Charon 不在本地另存响应体。

仅对 GET / HEAD 的静态资源（脚本、样式、图片、字体、Wasm 和二进制文件）及其 304 响应放行。要求上游明确指定 `public` 和 `max-age`，且不含会话相关字段或不支持的缓存指令。HTML、JSON、携带 Set-Cookie 的响应及重定向等继续使用 `private, no-store`。浏览器缓存可能跨账号保留，站点不得将个性化内容标为公开静态资源。

## 系统接入与日志

| 平台 | 浏览器接入 | 日志目录 |
|---|---|---|
| macOS | 回环 UDP `127.0.0.1:15353`、独立回环 IP 的 TCP 443、分域解析与临时 SSL 信任 | `~/Library/Logs/Charon` |
| Windows | 独立回环 IP 的 UDP 53 和 TCP 443、域名后缀 NRPT 规则与临时证书信任 | `%LOCALAPPDATA%\Charon\Logs` |
| Linux | 使用应用内检测 | `$XDG_STATE_HOME/charon/logs`，默认 `~/.local/state/charon/logs` |

桌面端分开记录浏览器请求与站点检测。排查访问失败时，先按域名和时间定位请求，再核对通道、目标地址、状态与错误分类。记录中的目标是选中的实例，连接失败时也可能出现。

[日志](src/logs.rs) 在响应流结束后入队。每类最近保留 2,000 条记录，JSONL 文件达到 4 MiB 时轮换，最多保留 3 份备份。无法写入时退回内存，队列拥堵时统计丢失条数。日志按操作系统用户共享，包含内网地址。分享前请脱敏。

[macOS 辅助代码](src/macos/) 和 [Windows 辅助代码](src/windows/) 随应用编译。停止接入或退出时撤销本次创建的系统设置。异常退出后，下一次启动接入时检查恢复记录。macOS 的回环、代理例外与恢复测试可在仓库根目录运行，无需管理员权限。

```sh
python3 -B -m unittest discover -s charon/app/tests -p 'test_*.py'
```
