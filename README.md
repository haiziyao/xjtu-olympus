# XJTU Olympus

西安交通大学校园应用的 Rust 中间件。工作区提供两组能力，分别用于访问学校已有的业务系统，以及发现和转发自行部署的校内服务。

[crates.io · xjtu-login-core 0.1.0](https://crates.io/crates/xjtu-login-core/0.1.0) · [接入指南](xjtu-login-core/README.md) · [服务清单](xjtu-login-core/README.md#组合查询清单) · [许可条件](xjtu-login-core/README.md#许可证)

## 选择组件

| 开发目标 | 引入或部署 | 职责 |
|---|---|---|
| 统一登录、请求任意业务 URL | [xjtu-login-core](xjtu-login-core/README.md) | 按账号维护 CAS、Direct 和 WebVPN 会话 |
| 查询个人资料、成绩、课表、校园卡 | 同一 crate 的 [`service` 特性](xjtu-login-core/README.md#service) | 将站点响应解析成 Rust 类型，按需合并多个来源 |
| 在应用中接入私有域名和本地 HTTPS | [Charon](charon/README.md) | 匹配服务名、解析 DNS、按域名转发请求 |
| 管理自建服务的地址与可用性 | [Atlas](atlas/README.md) 和 [Hermes](hermes/README.md) | 注册节点、探活、更新服务目录 |

## 在 Rust 应用中访问学校系统

### 登录与 HTTP 请求

在 `Cargo.toml` 的 `[dependencies]` 下添加一行。应用提供 Tokio 运行时。

```toml
xjtu-login-core = "0.1.0"
```

传入原始业务 URL。第一次请求已知站点时，上下文会按需认证。下面的函数读取 LMS 本人资料。

```rust
use xjtu_login_core::{Account, AccountContext, Value, endpoints};

async fn profile(username: &str, password: String) -> Result<Value, Box<dyn std::error::Error>> {
    let ctx = AccountContext::new(Account::new(username, password)?)?;
    Ok(ctx.get(endpoints::LMS_PROFILE).send_json().await?)
}
```

长期运行的应用为每个账号保留一个 `AccountContext`，后续请求复用会话。Auto 默认直连，仅对[已登记的受限站点](xjtu-login-core/README.md#auto-如何选择通道)提前探测网络。业务请求失败不会触发换路重放。

### 校园数据服务

需要结构化数据时，将上面的依赖声明替换为下面这一行。`service` 默认关闭，启用后可直接调用 `ctx.services()`。

```toml
xjtu-login-core = { version = "0.1.0", features = ["service"] }
```

```rust
use xjtu_login_core::{AccountContext, service::{Me, Result}};

async fn overview(ctx: &AccountContext) -> Result<Me> {
    ctx.services().composite().me().term().gpa().balance().await
}
```

`me()` 读取本人资料和扩展学籍，后续三个选项追加学期、学业统计和余额。各字段可以独立失败，应用可保留其余结果。详见 [组合查询与错误处理](xjtu-login-core/README.md#组合查询清单)。

学校要求短信、图形验证码或身份选择时，需要应用提供交互回调。可参考 [上下文构造](demo/src/lib.rs) 和 [终端交互实现](demo/src/auth.rs)。接入学校系统无需部署下述服务发现组件。

## 校内服务发现与转发

```text
服务发现    Hermes ──心跳与健康状态──▶ Atlas ◀──目录刷新── Charon
请求转发    浏览器 ──本地 HTTPS──▶ Charon ──直连或 WebVPN──▶ 校内服务
```

[Hermes](hermes/README.md) 在节点上探测校园网地址和服务健康状态。[Atlas](atlas/README.md) 维护有租期的目录，按分组返回健康实例与访问建议。双方使用 [proto](proto/README.md) 定义的类型和接口。业务响应由客户端从校内服务取得。

[Charon](charon/README.md) 提供路由查询、本地转发、命令行和桌面客户端。

## 工作区开发

使用支持 Rust 2024 Edition 的工具链。以下命令均从仓库根目录执行。

| 验证对象 | 命令 |
|---|---|
| 本地登录库，默认功能 | `cargo test --manifest-path xjtu-login-core/Cargo.toml` |
| 本地登录库，含服务层 | `cargo test --manifest-path xjtu-login-core/Cargo.toml --features service` |
| 已发布版本的消费端 | `cargo test -p demo --all-targets` |

[Demo](demo/README.md) 从 crates.io 获取依赖。修改工作区的登录库后，请用前两条命令验证本地代码。部署配置可参考 [Atlas 服务模板](deploy/systemd/atlas.service.example) 和 [Hermes 服务模板](deploy/systemd/hermes.service.example)。

## 许可

[xjtu-login-core](xjtu-login-core/LICENSE) 的原创代码采用 `MIT-Except-Anthropic v1.0` 自定义源码可用许可证。直接或间接依赖该库的项目须遵守排除 Anthropic, PBC 的条款并向下游传递。其他组件自身的许可见各自目录。
