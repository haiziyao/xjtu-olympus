# XJTU Olympus

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-ce422b?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![xjtu-login-core on crates.io](https://img.shields.io/crates/v/xjtu-login-core?label=xjtu-login-core&logo=rust)](https://crates.io/crates/xjtu-login-core)
[![CI](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml/badge.svg)](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml)

**Olympus 是为西安交通大学校园应用提供登录、服务发现和网络访问能力的一组 Rust 中间件。**

[下载 Charon 0.1.5](https://github.com/haiziyao/xjtu-olympus/releases/tag/charon-v0.1.5) · [使用 Charon](charon/README.md) · [开发校园应用](xjtu-login-core/README.md) · [部署校内节点](hermes/README.md) · [了解系统架构](docs/01-requirements-and-architecture.md)

## 为什么做 Olympus

宿舍里的一台香橙派，足以运行一个社区网站。但校园网重新分配 IP 后，同学收藏的地址可能失效。离开学校后，即使知道新地址，也未必能直接访问。把整套服务搬到云上，又要为计算、存储和带宽付费。

我们想让网页和数据留在校内设备上，让云端只维护一份服务目录。设备换了 IP，节点会重新上报。学生换了网络，仍然可以在浏览器里打开同一个地址。

开发校园应用时，另一个反复出现的问题是登录。课表、成绩和校园卡分散在不同系统，每个应用都要处理认证、会话和接口变化。**Login Core** 把这些工作集中到一个可独立使用的库中。只需要查询学校数据的开发者，可以直接使用它，无需部署服务目录。

## 中间件全景

| | 组件 | 运行位置 | 职责 |
|:---:|---|---|---|
| <img src="assets/icons/atlas.svg" width="52" alt="Atlas"> | [**Atlas**](atlas/README.md) · 阿特拉斯 | 云端 | 维护服务目录，移除过期节点，向客户端返回健康实例和访问建议。 |
| <img src="assets/icons/hermes.svg" width="52" alt="Hermes"> | [**Hermes**](hermes/README.md) · 赫尔墨斯 | 校内主机 | 发现本机校园网地址，检查服务健康状态，用心跳把变化告诉 Atlas。 |
| <img src="assets/icons/charon.svg" width="52" alt="Charon"> | [**Charon**](charon/README.md) · 卡戎 | 用户设备 | 解析私有域名，找到目标服务，通过直连或 WebVPN 把请求送到校内节点。 |

两项共享能力让不同应用和组件可以协作。

| 组件 | 解决的问题 |
|---|---|
| [**XJTU Login Core**](xjtu-login-core/README.md) | 为每个账号管理认证、选路与会话，提供 HTTP 请求器和可选的校园数据服务。 |
| [**Proto**](proto/README.md) | 统一节点、服务、心跳和路由的表示，让上报端、注册中心和客户端对同一份目录有一致的理解。 |

## 一次访问如何到达校内节点

以 `openlife.hub.xjtu.cn` 为例。Hermes 将节点地址和服务健康状态上报给 Atlas。Charon 从目录获取可用实例，根据本机网络选择直连或 WebVPN。整个过程中，Atlas 只处理目录信息。

```mermaid
flowchart LR
    H["Hermes · 校内节点"] -->|心跳与健康状态| A["Atlas · 云端目录"]
    A -->|实例与访问建议| C["Charon · 用户设备"]
    B["浏览器"] -->|固定域名| C
    C -->|直连| S["OpenLife"]
    C -->|WebVPN| V["学校网关"]
    V --> S
```

## 选择 Charon 入口

| 你的目标 | 入口 |
|---|---|
| 用常用浏览器访问 Welcome、Chat 或 OpenLife | [Charon 桌面应用](charon/app/README.md) |
| 在自己的 Rust 程序里使用域名匹配、DNS 或本地 HTTPS | [Charon Core](charon/core/README.md) |
| 理解目录刷新、认证、转发与日志如何协作 | [桌面运行机制](charon/app/RUNTIME.md) |

## 校园应用开发

- [Login Core](xjtu-login-core/README.md) 提供账号上下文、自动选路和 HTTP 请求器。启用 `service` 后可按站点、业务领域或[常用场景](xjtu-login-core/README.md#组合查询清单)取数。
- [示例项目](demo/README.md) 使用 crates.io 发行包，展示如何用一个账号查询个人资料、学业与校园生活数据。
- [部署与架构](docs/01-requirements-and-architecture.md) 说明自建服务从注册到访问的过程，包括[注册中心](docs/02-atlas-design.md)、[节点上报](docs/03-hermes-design.md)和[客户端](docs/04-charon-design.md)的职责。

## 许可范围

Olympus 原创代码与文档采用 [MIT + NO CLAUDE（MITNC-1.0）](LICENSE)。[上游协议](https://github.com/the-shop/mitnc) 以 MIT 为基础，限制特定主体使用，属于源码可用许可。第三方材料沿用原许可，见 [第三方声明](xjtu-login-core/THIRD_PARTY_NOTICES)。已发行版本以随包许可为准。

## 开发与发布

日常开发推送到 `dev`。[CI](.github/workflows/ci.yml) 在 Windows、macOS 和 Linux 上运行工作区测试与 Clippy，同时[构建桌面端](.github/workflows/charon-desktop.yml)，包括两种 Mac 架构。Windows 任务还会验证分域 DNS、HTTPS、安装和卸载。

所有任务通过后，工作流仅将已验证的 `dev` 最新提交快进到 `main`。如果主线有独立提交，请先把 `main` 合入 `dev`，解决冲突后重新推送。拉取请求只执行检查。正式版单独发布到 [Releases](https://github.com/haiziyao/xjtu-olympus/releases)。

发布 Charon 时，先在 `dev` 同步更新应用版本与 [发布说明](charon/RELEASE.md)。自动合入后，从 `main` 手动运行 [Publish Charon](.github/workflows/charon-release.yml)，填写对应的 CI 运行 ID。工作流核对提交、版本和四个平台产物，生成 SHA-256 清单，发布 `charon-v<版本>`。构建产物保留 14 天。

[阿里云 OSS 同步](https://github.com/haiziyao/XJTU-Launcher/actions/workflows/charon-oss.yml) 在 Launcher 仓库内独立运行，复用桶权限，校验 Charon 的签名、版本与文件名，再上传三个更新包，回读一致后才更新 [Charon 专用清单](https://xjtu-launcher.cn/download/v0.0.0/Charon-latest.json)。清单使用网关支持的固定路径，实际安装包按版本存放。Launcher 的 `latest.json` 不变。

该工作流在 Launcher 的 `codex/charon-oss` 分支。进入默认分支前，发布正式版后用 `bash charon/app/scripts/sync-oss.sh` 触发同步并校验公网清单。进入默认分支后，计划任务每 4 小时检查一次。
