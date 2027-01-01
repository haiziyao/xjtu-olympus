# xjtu-login-core

> [!WARNING]
> **禁止 Anthropic 及 [MITNC-1.0 第 2 条](LICENSE) 所列主体使用本项目。** 分发、再许可与衍生作品须保留该限制。复制本项目或其实质部分时须保留版权声明、许可声明和第 2 条。
>
> **Anthropic and all other parties excluded under [Section 2 of MITNC-1.0](LICENSE) may not use this work.** The exclusion applies to redistribution, sublicensing and derivative works. Keep the copyright notice, permission notice and Section 2 with copies or substantial portions.

[![MIT + NO CLAUDE](https://img.shields.io/badge/License-MITNC--1.0-b31b1b)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-ce422b?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![xjtu-login-core on crates.io](https://img.shields.io/crates/v/xjtu-login-core?label=xjtu-login-core&logo=rust)](https://crates.io/crates/xjtu-login-core)

[crates.io · 0.3.1](https://crates.io/crates/xjtu-login-core/0.3.1) · [组合查询清单](#组合查询清单) · [MITNC-1.0](#许可证)

一个账号对应一个 `AccountContext`。它管理 CAS 登录、Direct 和 WebVPN 会话。应用既可以直接发送 HTTP 请求，也可以按需启用校园数据服务。两种用法共用账号和会话。

| 你想做什么 | 从这里开始 |
|---|---|
| 用已有地址请求校园资源 | [读取第一个接口](#读取第一个接口) |
| 查询个人资料、学业或生活信息 | [组合查询清单](#组合查询清单) |
| 在多个应用里统一客户端标识 | [固定请求头和设备号](#固定请求头和设备号) |
| 直接运行一份完整项目 | [Demo](https://github.com/haiziyao/xjtu-olympus/tree/main/demo) |

## 安装

**0.3.1** 保留 0.3.0 的接口。启用 `service` 后，可以通过 `timetable().classes_with_calendar(range)` 同时读取指定日期的课程和已公布的学期日期。校园卡流水将二维码支付计入支出，`Transaction::is_income()` 只识别已知的收入类型。图书馆座位管理支持新版移动页面中的签到和取消链接。

| 需要的能力 | 在项目目录执行 |
|---|---|
| 登录、选路、HTTP 请求 | `cargo add xjtu-login-core@0.3.1` |
| 再加上个人资料、课表、成绩、校园卡等服务 | `cargo add xjtu-login-core@0.3.1 --features service` |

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

启用 `service` 后，无账号查询使用 `PublicServices::new()`。账号查询从 `ctx.services()` 开始。两者的公开方法都走无 Cookie 的独立客户端，公开请求失败时不会尝试登录。

```toml
[dependencies]
xjtu-login-core = { version = "0.3.1", features = ["service"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use xjtu_login_core::service::prelude::*;

async fn overview(ctx: &AccountContext) -> Result<()> {
    let notices = PublicServices::new().notices().latest(Channel::Dean).await?;
    let svc = ctx.services();
    let grades = svc.academic().grades().await?;
    let current = svc.academic().current_term().await?;
    let exams = svc.academic().exams().term(current).await?;
    let events = svc.attendance().events().range(DateRange::today()).page(1).await?;
    let me = svc.profile().me().with_enrollment().await?;
    let student = me.student.require()?;
    Ok(())
}
```

登录需要短信、图形验证码或身份选择时，通过 `AccountContext::builder(account).on_challenge(handler)` 注册交互处理器。

### 领域入口

简单查询直接 `.await?`。可选参数由查询对象设置，创建查询时不会联网。下面省略 `svc.` 和 `.await?`。完整编译检查见 [tests/domains.rs](tests/domains.rs)。

| 领域 | 调用举例 |
|---|---|
| 个人 | `profile().student()`、`profile().identity()`、`profile().enrollment()` |
| 教务 | `academic().grades().term(term)`、`academic().exams()`、`academic().free_rooms(window)` |
| 课表 | `timetable().classes(range)` |
| 日程 | `agenda().events()`、`agenda().today()` |
| 考勤 | `attendance().records(range).page(2)` |
| 请假 | `leave().preview(LeaveKind::Personal)`、`leave().history().status(status)` |
| 学习 | `learning().courses()`、`learning().todos().all().course(id)`、`learning().replay(id)` |
| 待办 | `tasks().todos(page)`、`tasks().counts()` |
| 消息 | `messages().list(page)`、`messages().history(page)` |
| 办事 | `campus().categories()` |
| 财务 | `finance().balance()`、`finance().transactions(range)`、`finance().coupons()` |
| 校车 | `bus().lines(date)` |
| 公告 | `notices().latest(Channel::Dean)` |
| 通讯录 | `directory().teachers(name, page)`、`directory().departments()` |
| 图书馆 | `library().textbooks(keyword, page)`、`library().free_seats(area)`、`library().current()` |
| 场馆 | `venues().projects(page)`、`venues().availability(project, date)`、`venues().facilities()` |
| 体育 | `sports().running().rules()`、`sports().fitness().years()`、`sports().courses().student()` |

无账号可读班线、七个公告频道、通讯录、教材检索、场馆项目与余量、乐跑规则。体育个人信息与课程回放元数据仅支持直连。回放只在内存中换票，不播放视频。图书馆座位使用 WebVPN，拒绝明文直连。场馆公开余量来自 HTTP，仅供展示。

### 组合查询清单

V3 移除了公开的 `site()` 和 `composite()`。通过领域方法获取相同业务数据，应用自行组合独立面板。

| 旧入口 | V3 入口和默认范围 |
|---|---|
| me | `profile().me()` 默认只取学生资料。学籍使用 `.with_enrollment()`，也可选 `.term().balance()` |
| today / schedule | `agenda().today()` 或 `agenda().range(range)`，课表、考试、作业截止日。门户日程单独使用 `events()` |
| semester | `academic().semester(term)` 默认成绩与统计，可选 `.grades().exams().evaluations()` |
| course | `learning().course(id)` 默认活动与作业，显式选择 `.submissions()` 才展开提交计数 |
| pending | `tasks().pending()` 默认学习作业和办事待办首页，可选评教 |
| wallet | `finance().summary(range)` 默认余额、支出与加餐券，可选 `.transactions().daily()` |
| spaces | `academic().free_rooms(window)`、`library().free_seats(area)` 和 `bus().lines(date)` |
| inbox | `messages().list(page)` 和 `notices().latest(channel)` |

指定组合字段后，只查询所选项及其依赖。个人资料始终包含基础身份。组合构建器的 `.all()` 开启该组合全部字段。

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
| 作业 | `course(id)` 按需读取提交记录，最多并发两项。只要活动列表就选 `.activities()`。`submission_count` 为 `Ready(0)` 表示没有记录。待办消失不能证明已提交 |
| 分页与详情 | `svc.messages().list(page)` 和 `svc.tasks().todos(page)` 读取门户后续页。`svc.learning().submissions(activity_id)` 获取提交明细 |
| 空间 | `RoomWindow` 需要 `date`、`campus`、`building`、`start`、`end`。图书馆返回当前快照，无法推断未来预约余量 |

- `ctx.services().postgraduate()` 选择研究生课表、考勤、请假与成绩。研究生成绩只走 GMIS，支持学期过滤，当前不提供研究生考试、评教、空教室和学分统计。
- 114 项操作中有 113 项接入，包括 5 项内部依赖。工作人员核销被阻止，扫码权限可查。登记与编译通过均不能证明当前账户能完成请求。请假业务码 104 表示功能未开放，不能视为空历史。
- 预约先调用 `library().prepare_booking(seat)`，核对 `draft.preview()` 后由用户明确确认，再消费草稿。草稿有效期 60 秒，注销失效。遇到 `ReservationError::OutcomeUnknown` 先查本人记录，禁止重放。

### 读写与确认

查询消息详情会影响已读状态。准备阶段返回待确认对象，只允许在实际打开时消费。上传、作业暂存和正式提交也是三个独立动作。

```rust
use xjtu_login_core::service::prelude::*;

fn preview_leave(svc: &Services, request: LeaveApplication) -> Result<()> {
    let pending = svc.leave().prepare_apply(request)?;
    let _preview = pending.preview();
    // 展示后等待用户决定。丢弃对象不会提交。
    Ok(())
}
```

| 业务 | 先生成待确认对象 |
|---|---|
| 消息详情 | `messages().detail(id)?` |
| 请假 | `leave().prepare_apply(request)?`、`prepare_upload(name, mime, bytes)?`、`prepare_withdraw(id)?`、`prepare_cancel(id)?` |
| 课程 | `learning().prepare_upload(name, bytes).await?`、`save_draft(homework).await?`、`submit(homework).await?` |
| 体测与乐跑 | `sports().fitness().prepare_book(slot)?`、`prepare_cancel(slot)?`、`prepare_exemption(form)?`、`sports().running().prepare_exemption()?` |
| 赛事 | `sports().events().prepare_registration(id)?`、`prepare_withdrawal(id)?` |
| 场馆 | `venues().book(project, date, stock_ids).await?`、`cancel(order_id).await?`、`prepare_order(order_id, details_id)?` |

确认对象绑定会话，有效期 60 秒。`preview()` 供本人核对，`confirm().await` 消耗对象。准备阶段可能查询身份、库存和目标状态。写入不自动重放，`Error::OutcomeUnknown` 时必须先查现状。文件登记和内容传输分两步，中断可能留下登记记录。

### Extension · 思源网盘

启用 service 后，账号入口复用思源学堂会话。扩展只列出本人云端目录元数据，文件名和目录编号应当作私人信息处理。

```rust
let drive = svc.extension().drive();
let root = drive.list().await?;
let matches = drive.list().folder(folder_id).keyword("讲义").page(1).page_size(20).await?;
let bytes = drive.used_storage().await?;
```

默认根目录第 1 页，每页 50 项，上限 100。已用字节数复用学习领域。分片映射、本地虚拟目录和 WebDAV 由客户端管理。

### 联调记录

- 2026-12-26 使用 V3 复验此前 58 项历史通过记录，全部通过。新增体育场次详情、思源网盘根目录、子目录及检索验证。先用 `sports().fitness().available_dates(plan_id, location_id)` 查日期。
- 学籍授权回调循环、评教 403、请假业务码 104、体育预约检查业务码 0、体育成绩 500 均按失败处理。部分操作需要真实的课程、订单或赛事标识。

- 2026-12-25 验证了 `messages().unread_count()`、`campus().reservations()`、`bus().reservations()`、`academic().mobile_grades()`、研究生院公开公告及扫码权限查询。
- `campus().my_services()`、赛事列表和本人赛事返回 HTTP 404。体育成绩缺少可确认的分数，按结构错误返回。场馆订单需核对绑定学号，身份冲突立即停止。未在线执行写入或使用研究生身份。

### 认证与身份

- `ctx.services()` 默认使用 Auto。固定通道可用 `ctx.services().policy(AccessPolicy::WebVpn)` 或 `AccessPolicy::Direct`。扩展站点共用账号的 CAS 会话，各自认证，业务失败不会自动换路。
- 同一 `AccountContext` 的不同服务句柄共用业务令牌。门户、校园卡、加餐券、Hello 和本研课表按通道、会话代及站点隔离。并发首次换票合并，只缓存换票结果。收到明确失效响应时，只读查询至多刷新一次。清理通道后重新认证。
- 使用数字学号登录时，Core 自动将它作为预期学号。使用登录别名时，可在 Builder 上指定 `expected_student_number`。没有预绑定的别名只能核对后续学号是否与首次取得的值一致。发现学号冲突时，组合查询会拒绝合并。

## 许可证

本仓库的原创代码采用 [MIT + NO CLAUDE（MITNC-1.0）](LICENSE)。通过 crates.io 安装时，请查看对应发行包的 [LICENSE](https://docs.rs/crate/xjtu-login-core/0.3.1/source/LICENSE)。第三方材料见 [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES)。
