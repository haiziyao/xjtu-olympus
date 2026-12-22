# xjtu-login-core

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-ce422b?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![xjtu-login-core on crates.io](https://img.shields.io/crates/v/xjtu-login-core?label=xjtu-login-core&logo=rust)](https://crates.io/crates/xjtu-login-core)

[crates.io · 0.2.0](https://crates.io/crates/xjtu-login-core/0.2.0) · [组合查询清单](#组合查询清单) · [MITNC-1.0](#许可证)

一个账号对应一个 `AccountContext`。它管理 CAS 登录、Direct 和 WebVPN 会话。应用既可以直接发送 HTTP 请求，也可以按需启用校园数据服务。两种用法共用账号和会话。

| 你想做什么 | 从这里开始 |
|---|---|
| 用已有地址请求校园资源 | [读取第一个接口](#读取第一个接口) |
| 查询个人资料、学业或生活信息 | [组合查询清单](#组合查询清单) |
| 在多个应用里统一客户端标识 | [固定请求头和设备号](#固定请求头和设备号) |
| 直接运行一份完整项目 | [Demo](https://github.com/haiziyao/xjtu-olympus/tree/main/demo) |

## 安装

在已有 Tokio 运行时的项目中，按需要选择一条命令。

| 需要的能力 | 在项目目录执行 |
|---|---|
| 登录、选路、HTTP 请求 | `cargo add xjtu-login-core@0.2.0` |
| 再加上个人资料、课表、成绩、校园卡等服务 | `cargo add xjtu-login-core@0.2.0 --features service` |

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
- 首次优先向实际目标发送请求，尊重现有代理。直连连接时限为配置值与 1.5 秒的较小者。明确建连失败时，无请求体 GET/HEAD 和站点首次认证入口可以回退一次。已收到的 HTTP 错误（包括 502）、证书错误、协议错误和认证错误不会触发换路。
- 仅对固定安全入口及 Core 内部明确的只读查询，400 ms 仍未收到响应头时，才并行匿名检查同一站点的 WebVPN 入口。备用检查不带账号 Cookie、原请求头或业务参数，不跟随跳转。若返回预期网关登录跳转，仍优先等待直连到 750 ms；直连未响应才取消等待并在另一通道重新构造读取。网关可达不保证账号有权限，慢直连可能因此被放弃。1.5 秒是备用检查预算，不是整个请求的硬超时；若备用检查失败，继续等待原请求。固定策略、写操作、认证提交和后续跳转不竞速。
- 偏好按账号和源隔离。WebVPN 偏好 60 秒后先复用，并按需在后台匿名复查，每分钟至多一次，未经更新最多保留 5 分钟。已知换网时调用 `ctx.clear_route_preferences()`，不注销会话。`mode_for` 只读偏好；认证实际通道见 `SsoGrant::mode`。移除 `campus_mode`、`invalidate_network_probe` 和 `SsoSite::mode`。

可选预热只检查指定站点的匿名入口，不准备登录会话，不会提前请求密码或验证码。按输入顺序返回每个目标的结果，重复目标合并。正常调用不依赖预热。需要 Tokio runtime 和时间驱动。

```rust
use xjtu_login_core::{AccountContext, RouteTarget};
# async fn prepare(ctx: &AccountContext) {
let routes = ctx.prewarm(&[RouteTarget::Undergraduate, RouteTarget::Library]).await;
# }
```

|按网络选路的源|用途|
|---|---|
|`https://bk-kq.xjtu.edu.cn`|本科考勤|
|`https://yjs-kq.xjtu.edu.cn`|研究生考勤|
|`http://gste.xjtu.edu.cn`|研究生评教|
|`http://rg.lib.xjtu.edu.cn:8086`|图书馆座位|

## 选路基准

在仓库根目录运行，使用本机的 Python 3.9+ 和已缓存的 Cargo.lock 依赖。不需要 Launcher、Charon 或真实账号。输出为 JSON Lines，Cargo 日志走 stderr。

```sh
python3 xjtu-login-core/scripts/benchmark.py loopback --samples 3000 > loopback.jsonl
python3 xjtu-login-core/scripts/benchmark.py timeout > timeout.jsonl
python3 xjtu-login-core/scripts/benchmark.py hedge > hedge.jsonl
# 以下两项仅在需要真实网络测试时运行，不跟随跳转
python3 xjtu-login-core/scripts/benchmark.py anonymous > anonymous.jsonl
python3 xjtu-login-core/scripts/benchmark.py prewarm > prewarm.jsonl
```

- `loopback` 对比手动正确通道与 Auto 冷、热偏好。分别模拟直连可达和端口拒绝，校验业务 JSON。冷偏好仅清除选路记录，不重建连接池。`latency_us` 和 `failure_us` 分开统计成功/失败的 P50、P95、P99、最大值，空组为 null。`http_received` 是本地服务收到的 HTTP 请求数；`extra_attempts` 是超过每操作一次的逻辑发送尝试数，不能当作 TCP、DNS 或 TLS 次数。
- `hedge` 在回环环境下使用 100 个独立上下文，模拟 5 秒后返回 502 的直连和 60 ms 返回登录跳转的网关。校验选路结果和尝试次数，要求 P95 ≤ 1 秒、P99 ≤ 1.5 秒，不含认证时间。
- `prewarm` 在当前网络依次匿名预热四个目标，并检查立即复用的通道与请求数。入口不能验证时输出空通道并跳过该目标的重复测试，采集不完整会返回非零退出码。
- `timeout` 在本机用自定义解析器延迟 DNS，并接入真实回环 HTTP 服务。7 档连接时限 × 8 档解析延迟，记录连接阶段是否符合回退条件；不访问 WebVPN，不模拟校园网延迟分布。
- `anonymous` 每个源各做一次 Direct、WebVPN、首次 Auto 和复用同一上下文的 Auto。请求之间间隔 1 秒，遇 HTTP 429 提前停止并以非零状态退出。仅检查响应头，`elapsed_us` 不含业务解码。考勤以匹配该站点入口的 CAS 302 为成功；`gateway_login` 表示需要网关认证，不是登录成功。图书馆和评教只报告传输结果，`success` 为 null。退出码 0 表示采集完整，不表示业务可用。不要把一次真实采样当作成功率或分位数。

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

扩展站点使用 `ctx.site_login(policy, site)` 从各自的入口开始认证。Auto 根据认证入口应用站点规则，只有命中表的入口允许在建连失败时回退。后续请求器绑定此次认证所用的通道与会话代，清理后需重新发起流程。回调含一次性票据，禁止记录。

## Service

启用 `service` 后，`AccountContext` 直接提供 `services()`。应用无需单独依赖服务包。只有启用该特性时才引入日期处理库 `chrono`。

```toml
[dependencies]
xjtu-login-core = { version = "0.2.0", features = ["service"] }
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

本仓库的原创代码采用 [MIT + NO CLAUDE（MITNC-1.0）](LICENSE)。通过 crates.io 安装时，请查看对应发行包的 [LICENSE](https://docs.rs/crate/xjtu-login-core/0.2.0/source/LICENSE)。第三方材料见 [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES)。
