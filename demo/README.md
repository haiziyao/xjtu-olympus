# 校园查询示例

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)

本示例从 [crates.io](https://crates.io/crates/xjtu-login-core/0.1.1) 引入 `xjtu-login-core` 并启用 `service` 特性。示例源码适用[本目录许可](LICENSE)，依赖包适用其[发行版随附许可](https://docs.rs/crate/xjtu-login-core/0.1.1/source/LICENSE)。

从仓库根目录运行。所有示例共用 `demo/.env`，使用同一个 [认证入口](src/lib.rs) 和 [终端交互](src/auth.rs)。每条命令启动一个独立进程，进程退出后会话随之释放。

也可以单独复制 `demo/` 目录使用。复制时排除个人 `.env`，在新目录用 `.env.example` 创建配置，再执行 `cargo run`。

## 第一次运行

已有 `demo/.env` 可以直接跳到运行命令。首次配置时执行以下命令，然后在本机编辑 `demo/.env`，填写 `USERNAME` 和 `PASSWORD`。

```sh
cp -n demo/.env.example demo/.env
chmod 600 demo/.env
```

```sh
cargo run -p demo
```

终端会显示本人姓名、学号、院系，以及能够取到的学期、学分、估算 GPA 和余额。展示时注意遮挡个人信息。工作区已忽略 `.env`。单独复制 Demo 时也要把 `.env` 加入新项目的 `.gitignore`，只提交空白的 [配置模板](.env.example)。

## 选一个例子改

| 目标 | 从仓库根目录运行 | 看这里 |
|---|---|---|
| 个人概览，允许部分数据缺失 | `cargo run -p demo` | [入口](src/main.rs) · [结果处理](src/report.rs) |
| 分别调用 LMS 和教务领域服务 | `cargo run -p demo --example profile` | [profile.rs](examples/profile.rs) |
| 只查今天的课次、节次和教室 | `cargo run -p demo --example today` | [today.rs](examples/today.rs) |
| 本月累计支出和逐日明细 | `cargo run -p demo --example wallet` | [wallet.rs](examples/wallet.rs) |
| 查看 Auto 预计通道，直接读取 LMS JSON | `cargo run -p demo --example request` | [request.rs](examples/request.rs) |

在这个项目内，新建 `demo/examples/mine.rs` 即可复用账号和交互逻辑。下面的程序只需要当前学期。

```rust
#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let ctx = demo::context()?;
    let term = ctx.services().academic().term().await?;
    println!("{term}");
    Ok(())
}
```

运行 `cargo run -p demo --example mine`。在自己的项目中，按 [Service 接入说明](../xjtu-login-core/README.md#service) 构造上下文。`demo::context()` 是示例专用的辅助函数。

## 核对依赖

[Cargo.toml](Cargo.toml) 使用版本号依赖。执行 `cargo tree -p demo --depth 1` 可以看到当前解析到的版本。只修改相邻的 `xjtu-login-core/` 源码不会改变本例的行为。

```toml
xjtu-login-core = { version = "0.1.1", features = ["service"] }
```

## 遇到问题

- **无法读取配置**　程序固定从 Demo 包目录找文件，不读取仓库根目录的同名文件。密码含 `$`、空格或 `#` 时，建议用 dotenv 单引号包住整个值。
- **学校要求验证**　输入 `y` 才会发送短信。图形验证码按终端提示打开临时图片，身份编号从 1 开始。取消验证会停止本次认证。
- **只有部分字段显示失败**　先用 `request` 检查 LMS，再单独运行对应例子。各站点权限独立，空列表、余额为零和请求失败需要分开处理。
- **只想检查能否编译**　运行 `cargo test -p demo --all-targets`。不会执行示例的 `main`，无需学号和密码。

[全部组合查询](../xjtu-login-core/README.md#service) · [固定请求头、设备号与选路](../xjtu-login-core/README.md) · [工作区](../README.md)
