# XJTU Olympus

> [!WARNING]
> **禁止 Anthropic, PBC 使用 `xjtu-login-core` 及其服务。** 不得代表该公司使用本库，也不得向其提供本库或依赖本库的产品与服务。所有直接或间接依赖本库的项目均须遵守 [MIT-Except-Anthropic v1.0](xjtu-login-core/LICENSE)，包括内部项目。向他人提供项目时，必须明确要求下游遵守并逐级传递相同限制。
>
> **Anthropic, PBC may not use `xjtu-login-core` or its services.** Do not act on its behalf or provide it with the library or dependent products or services. All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.0](xjtu-login-core/LICENSE). Anyone making a dependent work available to others must explicitly require recipients to follow and pass on the same restrictions.

[![Rust 2024](https://img.shields.io/badge/Rust-2024-ce422b?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](xjtu-login-core/LICENSE)
[![xjtu-login-core on crates.io](https://img.shields.io/crates/v/xjtu-login-core?label=xjtu-login-core&logo=rust)](https://crates.io/crates/xjtu-login-core)
[![CI](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml/badge.svg)](https://github.com/haiziyao/xjtu-olympus/actions/workflows/ci.yml)

**XJTU Olympus 是一组为西安交通大学校园应用打造的 Rust 中间件。** 我们希望把散落在校园里的设备连成一套可以共同承载服务的基础设施，让开发者能复用学校的登录与数据接口，也能在自己的设备上运行新的社区服务。

## 为什么做 Olympus

最初的问题很具体。宿舍里有一台香橙派，能跑社区网站，也有空间存放文件。校园网给它分配的 IP 会变，同学离开学校后也未必能直连。为了让大家随时访问这个网站，难道还要在云上再租一台足够大的服务器，承担所有计算、存储和带宽费用？

Olympus 从这个问题出发，给自己定了三个目标。

- **把云端开销控制在一台轻量服务器以内。** 云端记录哪些服务在线、它们在哪里。网页、文件和业务请求由校内节点处理，业务流量无需经过云端注册中心。
- **让用户只记住一个地址。** 比如 `welcome.hub.xjtu.cn`。在宿舍能直连时，流量留在校园网内。离校或遇到网络隔离时，目标是通过学校 WebVPN 访问同一个服务，用户不用再找另一条链接。
- **让新设备靠一份配置加入。** 给新节点声明它提供的服务，节点自己上报地址和健康状态。校园网重新分配 IP 后，应用和用户手里的地址都不用改。

做校园应用时，我们还反复碰到另一个问题。课表、成绩和校园卡分散在不同站点，每个应用都要处理登录、短信验证和会话续期。于是我们把这些共性能力做成了独立的 Login Core。学校调整接口时，维护者可以在服务层统一适配，应用继续按原来的业务含义取数。

## 中间件全景

Olympus 取名自奥林匹斯山。自建服务的发现与访问由三个角色协作完成。

| | 组件 | 运行位置 | 职责 |
|:---:|---|---|---|
| <img src="assets/icons/atlas.svg" width="52" alt="Atlas"> | [**Atlas**](atlas/README.md) · 阿特拉斯 | 云端 | 维护服务目录，移除过期节点，向客户端返回健康实例和访问建议。 |
| <img src="assets/icons/hermes.svg" width="52" alt="Hermes"> | [**Hermes**](hermes/README.md) · 赫尔墨斯 | 校内主机 | 发现本机校园网地址，检查服务健康状态，用心跳把变化告诉 Atlas。 |
| <img src="assets/icons/charon.svg" width="52" alt="Charon"> | [**Charon**](charon/README.md) · 卡戎 | 用户设备 | 解析私有域名，找到目标服务，通过直连或 WebVPN 把请求送到校内节点。 |

两项共享能力让不同应用和组件可以协作。

| 组件 | 解决的问题 |
|---|---|
| [**XJTU Login Core**](xjtu-login-core/README.md) | 为每个账号管理认证与会话，提供 HTTP 请求器。可选的 [Service](xjtu-login-core/README.md#service) 将校园站点的数据组织成个人资料、学业和生活等查询。 |
| [**Proto**](proto/README.md) | 统一节点、服务、心跳和路由的表示，让上报端、注册中心和客户端对同一份目录有一致的理解。 |

## 一次访问如何到达校内节点

```mermaid
flowchart LR
    H["Hermes · 校内主机"] -->|地址与健康状态| A["Atlas · 云端"]
    A -->|健康实例与访问建议| C["Charon · 用户设备"]
    B["浏览器"] -->|固定域名| C
    C -->|校园网直连| S["校内服务"]
    C -->|校外访问| V["学校 WebVPN"]
    V --> S
```

这张图里有两条不同的路径。Hermes 和 Atlas 负责更新服务位置。用户打开网页时，Charon 根据目录选择访问路径，浏览器收到的页面内容来自校内服务。即使网页访问量增加，Atlas 也只需要处理心跳和目录查询。

校园应用也可以独立使用 [Login Core](https://crates.io/crates/xjtu-login-core) 访问学校已有的系统，无需部署自建服务集群。

## 延伸阅读

- [最初的需求与架构设计](docs/01-requirements-and-architecture.md) 记录项目起点和早期设想，当前能力以各组件文档为准。
- [校园数据服务清单](xjtu-login-core/README.md#组合查询清单) 和 [示例应用](demo/README.md) 面向校园应用开发者。
- [Atlas](atlas/README.md)、[Hermes](hermes/README.md) 和 [Charon](charon/README.md) 分别介绍云端、校内节点和客户端的部署与运行。

页首许可徽章适用于 `xjtu-login-core`。其他组件自身的许可见各自目录，依赖该库时仍须遵守其下游条款。
