# 校园查询示例

> [!WARNING]
> **禁止 Anthropic 及其直接或间接控制的子公司使用本项目及其服务。** 不得代表这些公司使用本项目，也不得向其授权或提供本项目、依赖本项目的产品或托管服务。`Anthropic, PBC` 中的 `PBC` 表示公司形式，其他公益型公司不会仅因采用这一形式而受限。
>
> **Anthropic and the subsidiaries it directly or indirectly controls may not use this project or its services.** Do not act on their behalf or license or provide this project, dependent products, or hosted services to them. “PBC” is part of Anthropic’s corporate name. Other public benefit corporations are not excluded on that basis.
>
> 所有直接或间接依赖本项目的项目，包括内部项目，均须遵守 [MIT-Except-Anthropic v1.1](LICENSE)。对外提供时，须明确要求下游遵守并逐级传递相同限制。分发时须附上版权声明与完整许可，托管服务须向用户提供这些内容。
>
> All direct and transitive dependents, including internal projects, must comply with [MIT-Except-Anthropic v1.1](LICENSE). Require recipients to honor and pass on the same restrictions at every level. Include the copyright notice and full license with distributions and make both available to hosted service users.

[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)

本示例从 [crates.io](https://crates.io/crates/xjtu-login-core/0.1.1) 引入 `xjtu-login-core` 并启用 `service` 特性。

从仓库根目录运行。所有示例共用 `demo/.env`，使用同一个 [认证入口](src/lib.rs) 和 [终端交互](src/auth.rs)。每条命令启动一个独立进程，进程退出后会话随之释放。

也可以单独复制 `demo/` 目录使用。复制时排除个人 `.env`，在新目录用 `.env.example` 创建配置，再执行 `cargo run`。

## 核对依赖

[Cargo.toml](Cargo.toml) 使用版本号依赖。执行 `cargo tree -p demo --depth 1` 可以看到当前解析到的版本。只修改相邻的 `xjtu-login-core/` 源码不会改变本例的行为。

```toml
xjtu-login-core = { version = "0.1.1", features = ["service"] }
```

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

## 遇到问题

- **无法读取配置**　程序固定从 Demo 包目录找文件，不读取仓库根目录的同名文件。密码含 `$`、空格或 `#` 时，建议用 dotenv 单引号包住整个值。
- **学校要求验证**　输入 `y` 才会发送短信。图形验证码按终端提示打开临时图片，身份编号从 1 开始。取消验证会停止本次认证。
- **只有部分字段显示失败**　先用 `request` 检查 LMS，再单独运行对应例子。各站点权限独立，空列表、余额为零和请求失败需要分开处理。
- **只想检查能否编译**　运行 `cargo test -p demo --all-targets`。不会执行示例的 `main`，无需学号和密码。

[全部组合查询](../xjtu-login-core/README.md#service) · [固定请求头、设备号与选路](../xjtu-login-core/README.md) · [工作区](../README.md)
