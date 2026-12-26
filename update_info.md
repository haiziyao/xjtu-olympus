# Login Core 0.3.0 迁移任务单

2026-12-26 · [crates.io](https://crates.io/crates/xjtu-login-core/0.3.0) · [Rust API](https://docs.rs/xjtu-login-core/0.3.0/xjtu_login_core/) · [调用示例](xjtu-login-core/tests/domains.rs)

请各项目分别认领，回报依赖版本、编译结果和还需要保留的本地实现。升级前核对 `cargo tree -d` 和 Cargo.lock，跨 crate 传递的 AccountContext 需来自同一版本。

| 项目 | 优先处理 | 验收 |
|---|---|---|
| Launcher Desktop | src-tauri 启用 0.3.0 的 service，替换旧站点与组合调用。思源网盘先迁移只读目录、检索和已用容量 | 确认私人字段无日志、公开数据无需登录、原有分片和 WebDAV 兼容 |
| Launcher Mobile | rust 与 Charon transport 同步对齐版本，迁移桥接层 | 检查单份 Core、换网和账号隔离，验证 Android 与 iOS 构建 |
| Charon | Olympus 工作区共享依赖升级到 0.3.0，确认 app、mobile、transport 类型一致 | 回归路由、会话失效、流式请求及换网，保持未认证请求不携带凭据 |
| Demo | 替换旧版本依赖和示例 | 离线编译，不提交用户配置 |

使用 `PublicServices::new()` 或 `ctx.services()`。公开接口使用隔离匿名客户端。业务调用迁移到领域方法，扩展走 `svc.extension().drive()`。消息详情也可能改变状态，和写操作一样需先预览再确认。遇到 OutcomeUnknown 先核对业务记录，不要自动重试。

服务端限制和未覆盖范围见 [README](xjtu-login-core/README.md#联调记录)。研究生账号和实际写入未在线验证。请保留错误展示，避免将无权限或异常变成空列表。

---

# Login Core Auto 迁移任务单

2026-12-22 · Olympus `dev` · 实现提交 `3e9473c244484559f50bf243a41f174666ef7632`

**C1 已由 Olympus 在本地完成，Launcher Mobile 认领 M1。** 这次移除了全局校园网探测，直接依赖本地 Core 的消费者需要改代码。本次不兼容升级的目标版本为 `0.2.0`，旧版 `0.1.1` 不包含这些改动。发布状态以 [crates.io](https://crates.io/crates/xjtu-login-core/0.2.0) 为准。先在消费项目用 `cargo tree -i xjtu-login-core` 核实来源，不能只看版本号。

在各自项目中以任务编号认领，回报「编号 / 消费端提交 / Core 来源与提交 / 测试结果 / 剩余阻塞」。不要互相改对方的代码，不要为了恢复编译给 Core 补回全局判断。

## C1 · Charon：已在 Olympus 工作区完成

- [x] `charon/app`、`charon/mobile`、`charon/transport` 共用 crates.io `xjtu-login-core 0.2.0`，不依赖本地未发布的 Core 代码。
- [x] `charon/transport/src/channel.rs` 按 Atlas 端点选择通道，换网清除冷却与 Core 偏好，旧网络在途结果不污染新网络。`lib.rs` 显式绑定通道，仅无正文 GET/HEAD 允许一次传输故障回退，不因 HTTP 状态码或认证失败重试。
- [x] `cargo check --locked --workspace`、Charon 的 46 个测试和 Clippy 通过，Android/iOS ARM64 Rust 目标已通过 `cargo check`。不包含真机登录或安装包验收。

## M1 · P0 · XJTU-Launcher-Mobile：迁移换网监听和处理依赖缺口

- [ ] `rust/src/charon/directory.rs:83,99,101`：移除旧探测调用。换网时清理 Core 偏好和移动端自身的端点状态，保留任务取消、目录刷新与 Android 网络刚恢复时的处理。不要每隔几秒清全局缓存或固定探测无关站点。
- [ ] `rust/Cargo.toml` 当前指向相邻 Olympus 的本地 Core，并固定了 `=0.1.1`；迁移时须与 `charon-transport` 统一使用 crates.io `0.2.0` 并更新锁文件。仅把 path 的版本号改为 `0.2.0` 仍会出现两套不同来源的 `AccountContext`。若联调必须使用本地 Core，请在消费端工作区根通过 `[patch.crates-io]` 统一来源，并用 `cargo tree --features live-services -d` 核查。**另有独立阻塞**：`rust/src/timetable.rs:155` 使用 `classes_with_terms`，该方法来自 Olympus 工作区另一个未提交的 `service/campus.rs` 改动，不在 `3e9473c` 中。先与课表适配负责人确认该变更的交付提交，或在移动端明确兼容已提交 API。干净检出验证，不要把本机能编译当作交付完成，也不要丢失空周与无学期的区分。
- [ ] 复用同一个 `AccountContext`。启动预热可选，只选本人对应的考勤入口及近期要访问的服务，不阻塞首屏，不在退出登录后继续旧账号的任务。图书馆确认、取消等操作不得在上层重复提交。
- [ ] 验收：在 Mobile 根目录执行 `cargo check --manifest-path rust/Cargo.toml`、`cargo test --manifest-path rust/Cargo.toml`。与 C1 合并验证 Android 构建及 Wi-Fi 和移动网络双向切换。记录首次失败阶段，区分选路、身份认证、站点授权和课表读取。

## D1 · P1 · XJTU-Launcher 桌面端与 Olympus demo：确认升级来源

- [ ] 桌面 `src-tauri/Cargo.toml` 与 Olympus `demo/Cargo.toml` 使用版本依赖，本地 Core 提交不会自动生效。核实锁文件及实际依赖树。迁移时显式改用 `xjtu-login-core = { version = "0.2.0", features = ["service"] }` 并更新锁文件，不把开发机绝对路径提交进仓库。
- [ ] 用下方迁移表检查调用点。若只调用原有公开业务接口，无需为了预热改启动流程。升级后验证手动 Direct、WebVPN、Auto 三种选择，并将实测阶段回填至 Launcher 的 `BUG-Android-Campus-Login.md` 或项目自己的验证记录。

## Q1 · P0 · 联调：真机与实际账号验收

- [ ] 校园网已联网、无 WebVPN 权限的账号：分别覆盖本科和研究生。清缓存后 Direct 和 Auto 均可登录并读取课表，不应因无关站点故障误走网关。额外覆盖慢校园网：网关登录页可达不等于该账号有权限。
- [ ] 校外常开代理、有 WebVPN 权限的账号：分别完成图书馆只读查询和评教入口访问，记录首次及复用时的实际通道、耗时与额外尝试数。不能只以网关 302 验收。切回校园网并通知换网后应重新优先直连。
- [ ] 验证验证码、短信、身份选择不并发提交。写操作和未知提交结果只用本地模拟验证，不用真实预约做压测。仅记录脱敏阶段、通道、状态分类和耗时，不保存凭据、票据、Cookie、回调地址或响应正文。

## API 迁移速查

| 原调用 | 现在的处理 |
|---|---|
| `ctx.invalidate_network_probe().await` | `ctx.clear_route_preferences()`，同步，不清登录会话 |
| `ctx.campus_mode(AccessPolicy::Auto).await` | 没有全局替代。对具体目标发起正常请求，优先由该请求选择通道 |
| `site.mode(&ctx, policy).await` | 需要站点认证时调用 `ctx.site_login(policy, site).await?`，读 `grant.mode`，后续用 `grant.requester` |
| `requester.mode_for(url).await?` | 仅本地预计通道；原始响应实际通道读 `response.extensions().get::<AccessMode>()` |

```rust
use xjtu_login_core::RouteTarget;

// 在已有账号上下文上按需调用。结果按输入顺序返回，逐项处理失败。
let hints = ctx.prewarm(&[RouteTarget::Undergraduate, RouteTarget::Library]).await;
```

另外两个目标是 `RouteTarget::Postgraduate` 和 `RouteTarget::Evaluation`。预热只检查固定匿名入口，不建立账号会话。Tokio 运行时需启用时间驱动。

Auto 尊重现有代理。仅明确安全的读取在直连 400 ms 仍无响应头时并行检查备用入口，直连优先至 750 ms。快速 HTTP 502 本身不触发换路。1.5 秒是备用检查预算，不是整个登录的硬超时；若备用入口无法验证，保留原请求。WebVPN 偏好超过 60 秒可先复用、后台复查，未更新最多保留 5 分钟。业务层不要复制这些计时器。

## 已有证据与发布边界

- 提交快照：Core 默认特性 40 个单测、3 个文档测试通过；全特性 68 个单测、4 个文档测试通过；Clippy 通过。另有 5 个显式运行的基准套件。原提交中的 Charon 编译阻塞由 C1 解决，见上方验证范围。
- 常开代理的 Mac：图书馆、评教首次 Auto 分别约 866 / 862 ms 到达 WebVPN 登录入口；校园网香橙派四个入口均走 Direct，未额外探测。均为匿名验证，非完整登录。慢代理本地模拟各 100 次，Mac / 香橙派 P99 约 845 / 827 ms。
- 复现入口：`xjtu-login-core/README.md` 的「选路基准」。`loopback`、`timeout`、`hedge` 只用本地环境；`anonymous`、`prewarm` 才会访问真实站点。批量采样只在本地做。
- Core 独立发布不代表上层已适配。消费者正式发版前仍需完成各自的编译验证和 Q1 真机验收。
