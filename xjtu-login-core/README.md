# xjtu-login-core

> [!WARNING]
> **禁止 Anthropic, PBC 以任何方式使用 `xjtu-login-core`，包括其 `service` 功能。** 任何人不得代表该公司使用本库，也不得向该公司提供本库、依赖本库的产品或托管服务，或授权该公司使用它们。
>
> **所有直接或间接依赖本库的项目都必须遵守 [MIT-Except-Anthropic v1.0](LICENSE)，仅供内部使用的项目也不例外。** 分发、转授权或向他人提供依赖项目时，必须明确要求接收方遵守同样的排除条款，并逐级传递该限制和下游义务。分发时须附上版权声明和完整许可证，托管服务须在法律声明或使用条款中向用户提供这些内容。
>
> **Anthropic, PBC is prohibited from using `xjtu-login-core` in any way, including its `service` feature.** No one may use this library on Anthropic’s behalf, provide the library or any dependent product or hosted service to Anthropic, or authorize Anthropic to use them.
>
> **All projects that depend on this library directly or transitively must comply with [MIT-Except-Anthropic v1.0](LICENSE), including projects used only internally.** When distributing, sublicensing, or otherwise making a dependent work available, you must explicitly require recipients to honor the same exclusion and pass it and the downstream obligations on at every level. Include the copyright notice and full license with distributions. For hosted services, make both available in the legal notices or terms of use.

[![Rust 2024](https://img.shields.io/badge/Rust-2024-ce422b?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MIT-Except-Anthropic](https://img.shields.io/badge/License-MIT--Except--Anthropic-b31b1b)](LICENSE)
[![xjtu-login-core on crates.io](https://img.shields.io/crates/v/xjtu-login-core?label=xjtu-login-core&logo=rust)](https://crates.io/crates/xjtu-login-core)

[crates.io · 0.1.0](https://crates.io/crates/xjtu-login-core/0.1.0) · [组合查询清单](#组合查询清单) · [MIT-Except-Anthropic v1.0](#许可证)

一个账号对应一个 `AccountContext`。它管理 CAS 登录、Direct 和 WebVPN 会话。应用既可以直接发送 HTTP 请求，也可以按需启用校园数据服务。两种用法共用账号和会话。

## 安装

在已有 Tokio 运行时的项目中，按需要选择一条命令。

| 需要的能力 | 在项目目录执行 |
|---|---|
| 登录、选路、HTTP 请求 | `cargo add xjtu-login-core@0.1.0` |
| 再加上个人资料、课表、成绩、校园卡等服务 | `cargo add xjtu-login-core@0.1.0 --features service` |

## 读取第一个接口

下面的函数接收应用提供的账号和密码，按默认 Auto 策略读取 LMS 本人资料。构造上下文时不会发出网络请求。

```rust
use xjtu_login_core::{Account, AccountContext, Value, endpoints};

async fn profile(username: &str, password: String) -> Result<Value, Box<dyn std::error::Error>> {
    let ctx = AccountContext::new(Account::new(username, password)?)?;
    Ok(ctx.get(endpoints::LMS_PROFILE).send_json().await?)
}
```

需要按业务含义读取字段时，可以直接跳到 [Service](#service)。学校要求二次验证时，以上函数会返回对应错误。交互式应用应在创建上下文时注册 `on_challenge`。

## 账号与会话

一个 `AccountContext` 绑定一个账号。切换账号时创建或取出该账号自己的上下文。独立构造的上下文即使使用相同学号也相互隔离。克隆共享同一份运行时状态，Direct 和 WebVPN 各自维护会话。应用负责按账号分开缓存与展示结果。

### 常用请求方式

下表假设已有 `ctx` 和受信任的原始业务地址 `url`。选路策略和是否允许自动认证可以分别设置。

| 需求 | 调用 |
|---|---|
| 按默认策略读取 JSON | `ctx.get(url).send_json().await?` |
| 查看预计通道 | `ctx.requester().mode_for(url).await?` |
| 固定直连 | `ctx.requester().direct().get(url).send().await?` |
| 固定 WebVPN | `ctx.requester().webvpn().get(url).send().await?` |
| 只复用已有会话 | `ctx.requester().auto_login(false).get(url).send().await?` |

### 登录与会话清理

- `ctx.login_webvpn()`、`ctx.ensure_login(mode, site)` 和 `ctx.warm_up(mode, &sites)` 均为异步操作。已知站点包括 LMS、LMS New 和教务，实际可用性取决于学校认证配置。未知站点只提供通道能力。`auto_login(false)` 仅复用已有会话。
- 使用 `.query()`、`.header()`、`.form()`、`.json()`、`.body()` 构造请求。`.send().await?` 返回原始响应，可通过 `extensions().get::<AccessMode>()` 获取实际通道。调用方处理普通业务跳转。`.send_json().await?` 只接受成功的 JSON 响应。
- 没有交互处理器时，验证码、短信和身份选择分别返回结构化错误。使用 `on_challenge` 传入异步处理器，按提示返回 Answer。短信必须明确确认才会发送，身份选择使用从零开始的下标。不要在处理器内重入同一通道认证。
- 默认保留密码至主动 `forget_password()` 或最后一个句柄释放。清除密码不会清空会话。`clear_session(mode)?` 仅替换本地通道，会保留密码，不能代替服务端注销。所有克隆共享这些操作。无磁盘持久化。

## Auto 如何选择通道

选路与登录是两个开关。`ctx.requester().auto_login(false)` 仍然按 Auto 选路，`ctx.requester().direct()` 则固定直连并保留按需认证。始终传入原始业务 URL，由请求器处理网关改写。

- 使用 `ctx.requester().direct()` 或 `.webvpn()` 固定通道。Auto 默认为 Direct，WebVPN 网关自身按网关处理。只有下表中的四个精确源才需要判断当前网络。未知域名和未登记的私有 IP 默认直连。应用可用 `ctx.requester().mode_for(url).await?` 查看预计通道，实际通道以响应为准。
- 对受限源，Core 在业务前并行匿名访问本科和研究生考勤登录入口，不跟随跳转。两者都返回 302 且指向学校 CAS 登录地址和对应站点回调才选 Direct，否则选 WebVPN。单项超时上限 1.5 秒。同一上下文共享结果 60 秒，换网后可调用 `ctx.invalidate_network_probe().await`。探测入口故障可能让校内请求改走网关。业务和认证失败不会触发换路。

|按网络选路的源|用途|
|---|---|
|`https://bk-kq.xjtu.edu.cn`|本科考勤|
|`https://yjs-kq.xjtu.edu.cn`|研究生考勤|
|`http://gste.xjtu.edu.cn`|研究生评教|
|`http://rg.lib.xjtu.edu.cn:8086`|图书馆座位|

## 固定请求头和设备号

默认 User-Agent 为 `xjtu-login-core`，不包含版本号。默认 `fpVisitorId` 由用户名和本机设备名确定。相同输入在不同应用、不同进程和不同安装目录会得到同一结果。无需共享文件，无随机值。软件版本、密码、User-Agent 和访问通道均不参与计算。

```rust
let ctx = AccountContext::new(Account::new(username, password)?)?;
let id = ctx.visitor_id();
```

有自定义配置的应用可使用以下入口。

```rust
let ctx = AccountContext::builder(account)
    .user_agent("MyCampusApp")
    .device_name("my-laptop")
    .build()?;
```

- 默认使用 macOS LocalHostName、Linux 内核主机名或 Windows COMPUTERNAME。设备改名、容器主机名变化会影响结果。同名电脑对同一账号会产生相同标识。读取失败时返回错误，调用方可显式传入相同的稳定名称。
- `derive_visitor_id(username, device_name)` 提供纯计算函数。用户名去掉两端空白，保留大小写和前导零。设备名去掉两端空白并将 ASCII 字母转小写。固定前缀 `xjtu-login-core/fpVisitorId` 后接一个零字节，然后依次追加两个字段各自的 8 字节大端 UTF-8 长度和内容。取 SHA-256 前 8 字节的小写十六进制表示。兼容样例 `00123` 和 `laptop-a` 得到 `30780639f04907e9`。
- `.visitor_id(value)` 直接覆盖最终值，优先于设备名，应用可在外部自行实现计算策略。避免记录标识。设备号不能证明设备所有权或取代学校要求的 MFA。

## 学号一致性

- 数字登录名默认按学号校验，保留前导零。使用其他登录名时，推荐在创建上下文时通过 `AccountContext::builder(account).expected_student_number(number).build()?` 绑定已知学号。
- 未指定预期学号的非数字别名会绑定首次从学号字段读到的合法值。这能检测后续冲突，不能独立证明首次返回的人员归属。独立上下文互不影响，共享句柄、两个通道和清理会话后的新请求都沿用同一绑定。
- LMS 和 LMS New 使用 `user_no`，教务使用 `datas.userId`。网关登录名和输入名均为数字时比对登录名。门户用户名、显示名、站点内部 ID 不参与学号比对。
- 认证探测和上述本人接口的 `send_json()` 返回 `Error::IdentityMissing` 或 `Error::IdentityMismatch`，不会在错误中包含真实标识。`send()` 保持原始流式响应，不解析业务内容。扩展适配器仅可将明确的学号字段传给 `ctx.check_student_number(...)`。

## 扩展站点

扩展站点使用 `ctx.site_login(policy, site)` 从各自的入口开始认证。Auto 根据认证入口应用站点规则，只有命中表的入口需要探测。后续请求器绑定此次认证所用的通道与会话代，清理后需重新发起流程。回调含一次性票据，禁止记录。

## Service

启用 `service` 后，`AccountContext` 直接提供 `services()`。应用无需单独依赖服务包。只有启用该特性时才引入日期处理库 `chrono`。

```toml
[dependencies]
xjtu-login-core = { version = "0.1.0", features = ["service"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use xjtu_login_core::service::prelude::*;

async fn overview(username: &str, password: String) -> Result<()> {
    let ctx = AccountContext::new(Account::new(username, password)?)?;
    let me = ctx.services().composite().me().term().balance().await?;
    let student = me.student.require()?;
    println!("{}", student.name);
    if let Some(term) = me.term.value() {
        println!("当前学期 {term}");
    }
    if let Some(cents) = me.balance.value() {
        println!("余额 {cents} 分");
    }
    Ok(())
}
```

登录需要短信、图形验证码或身份选择时，通过 `AccountContext::builder(account).on_challenge(handler)` 注册应用自己的交互处理器。上面的函数没有注册处理器，遇到交互会返回错误。

### 三种查询入口

以下示例共用 `let svc = ctx.services();`。

| 你关心什么 | 调用方式 |
|---|---|
| 某个站点返回的资料 | `svc.site().lms().profile().await?` |
| 一个业务问题 | `svc.academic().term().await?` |
| 一个页面需要的多份数据 | `svc.composite().me().term().gpa().balance().await?` |

领域入口包括 `profile`、`academic`、`learning`、`finance`、`timetable`、`portal` 和 `notices`。尚未封装的接口可以使用同一个上下文的 HTTP 请求器。

### 组合查询清单

先创建 `let svc = ctx.services();`。下表接在 `svc.composite()` 后，最后加 `.await?`。每项为只读查询。

|入口|默认范围|选择示例|
|---|---|---|
| `me()` | LMS 本人资料、联系方式、组织及 Hello 扩展学籍 | `.academic().life()` 或 `.gpa().balance()` |
| `today()` 或 `schedule(range)` | 课次、当前学期考试、作业截止，按北京时间筛选 | `.classes().exams()` |
| `semester(term)` | 本科教务有效成绩、学分和统计 | `.grades().exams().evaluations()` |
| `course(id)` | LMS 活动、课程待办和每项作业的提交记录数 | `.activities()` 或 `.submissions()` |
| `pending()` | LMS 作业、门户待办首页 | `.homework().portal().evaluations()` |
| `wallet(range)` | 余额、区间支出、可用加餐券 | `.balance()` 或 `.spent().daily().transactions()` |
| `spaces(window)` | 指定校区楼宇和节次的空闲教室、指定图书馆区域的当前空座 | `.rooms().buses()` |
| `inbox()` | 门户消息首页、教务处公告 | `.messages().channels(&[Channel::Dean, Channel::Graduate])` |

### 如何控制请求范围

`me()` 始终查询本人资料和扩展学籍。其他选项在此基础上追加。

| 需要的数据 | 追加调用 |
|---|---|
| 学期、累计成绩统计、LMS 课程、考试和评教 | `.academic()` |
| 余额、当月支出和加餐券 | `.life()` |
| 当前学期与余额 | `.term().balance()` |

其他组合显式选择时只查所选项及其依赖。比如 `today()` 只选 `.classes()`，跳过考试和作业。`.all()` 开启该组合已实现的所有选项。

### 部分失败怎么处理

组合调用成功后，各字段仍有独立状态。为必需项和可选项选择不同的错误处理方式。

| 状态 | 含义 | 推荐处理 |
|---|---|---|
| `Part::Ready(value)` | 已取得结果，可能是空数组或零 | 按真实值展示 |
| `Part::NotRequested` | 没有选择这个字段 | 隐藏对应区域 |
| `Part::Failed(err)` | 单个来源失败 | 提示暂不可用，保留其他结果 |

必需字段调用 `require()?`。可选字段用 `value()` 取引用、`error()` 获取失败原因。学号冲突会让整个 `me` 返回错误。请勿记录完整个人响应。

### 数据口径与限制

| 数据 | 解释 |
|---|---|
| 日期 | `DateRange::new(start, end)` 接收两个 `NaiveDate`，包含首尾日期。`today()` 和 `month_to_date()` 按北京时间计算 |
| 钱包 | 金额单位为分。支出只累加负向流水的绝对值。`daily()` 只列有支出的日期 |
| 成绩 | 已获学分只累计明确通过的课程。均分和绩点各按有对应数值的学分加权，仅供参考。成绩和课表不会按课程名自动合并 |
| 课程与考试 | `term_courses` 按 LMS 课程代码的九位学期前缀统计，未知课程单列。`upcoming_exam_count` 统计从今天起 14 个自然日内的本学期考试 |
| 作业 | `course(id)` 默认读取提交记录，最多并发两项。只要活动列表就选 `.activities()`。`submission_count` 为 `Ready(0)` 表示没有记录。待办消失不能证明已提交 |
| 分页与详情 | `svc.portal().messages(page)` 和 `svc.portal().todos(page)` 读取门户后续页。`svc.site().lms().submissions(activity_id)` 获取提交明细 |
| 空间 | `SpaceWindow` 需要 `date`、`campus`、`building`、`start`、`end` 和 `library_area`。图书馆返回当前快照，无法推断未来预约余量 |

- `ctx.services().postgraduate()` 可切换研究生课表，研究生教务尚未接入。
- 此前联调中，Hello 出现重复跳转，评教与空闲教室返回 HTTP 403。图书馆、作业提交记录和研究生课表未实测。请在目标账号和网络下单独验证。

Service 继承 Core 的固定 User-Agent 和由用户名、设备名派生的设备号，无需额外配置。详见[固定请求头和设备号](#固定请求头和设备号)。

### 认证与身份

- `ctx.services()` 默认使用 Auto。固定通道可用 `ctx.services().policy(AccessPolicy::WebVpn)` 或 `AccessPolicy::Direct`。扩展站点共用账号的 CAS 会话，各自认证，业务失败不会自动换路。
- 同一 `AccountContext` 的不同服务句柄共用业务令牌。门户、校园卡、加餐券、Hello 和本研课表按通道、会话代及站点隔离。并发首次换票合并，只缓存换票结果。收到明确失效响应时，只读查询至多刷新一次。清理通道后重新认证。
- 使用数字学号登录时，Core 自动将它作为预期学号。使用登录别名时，可在 Builder 上指定 `expected_student_number`。没有预绑定的别名只能核对后续学号是否与首次取得的值一致。发现学号冲突时，组合查询会拒绝合并。

## 许可证

本包原创部分采用 [MIT-Except-Anthropic v1.0](LICENSE) 自定义源码可用许可证。使用前请确认项目能接受以下条件。

- 无论直接引入本包，还是通过其他依赖间接使用，都要遵守本许可。内部使用也适用。
- 不得代表 Anthropic, PBC 行使许可权利，也不得授权该公司使用本包或依赖本包的产品，或向其提供这些产品及托管服务。
- 分发源码、二进制、封装库或提供服务时，须保留完整许可与版权声明，在对下游的条款中明确相同的排除限制，并要求下游逐级传递。托管服务应在法律声明或使用条款中提供这些内容。
- 自有代码可以保留兼容的其他许可，无须公开源码。单纯随附的独立软件不受这项依赖条件约束。第三方代码沿用原许可，详见 [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES)。

本许可含额外限制，不适用标准 MIT 标识。完整条款以英文许可证文件为准。
