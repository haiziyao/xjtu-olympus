# Login Core Auto 迁移任务单

2026-12-22 · Olympus `dev` · 实现提交 `3e9473c244484559f50bf243a41f174666ef7632`

**先认领 C1 和 M1。** 这次移除了全局校园网探测，直接依赖本地 Core 的消费者需要改代码。本次不兼容升级的目标版本为 `0.2.0`，旧版 `0.1.1` 不包含这些改动。发布状态以 [crates.io](https://crates.io/crates/xjtu-login-core/0.2.0) 为准。先在消费项目用 `cargo tree -i xjtu-login-core` 核实来源，不能只看版本号。

在各自项目中以任务编号认领，回报「编号 / 消费端提交 / Core 来源与提交 / 测试结果 / 剩余阻塞」。C1、M1 可并行；不要互相改对方的代码，不要为了恢复编译给 Core 补回全局判断。

## C1 · P0 · Charon：恢复传输层编译

- [ ] 在 `3e9473c` 的干净检出中，`charon/app/src/transport/channel.rs:60,68` 分别因 `invalidate_network_probe` 和 `campus_mode` 不存在报 `E0599`。若正在进行传输层拆分，对应位置在 `charon/transport/src/channel.rs`，只改当前实际编译的那一份。
- [ ] 换网时同步调用 `ctx.clear_route_preferences()`，保留 Charon 自己的端点冷却及失效逻辑。不要为决定一个端点是否直连而探测两个考勤站点。
- [ ] 检查 `Selector::direct` 和转发层已有的 `failed_direct`、`retry_request`。区分 Core 已登记的业务源和 Charon 自有端点。对后者由 Charon 管理按端点的选择，不能把 `mode_for()` 当作连通性证明。一次转发只能由一层负责回退，不能把两层重试相乘。
- [ ] 验收：在 Olympus 根目录执行 `cargo check -p charon-app`；拆分后另跑 `cargo test -p charon-transport`。覆盖独立端点故障、网络切换、显式通道及含正文请求不重放。

## M1 · P0 · XJTU-Launcher-Mobile：迁移换网监听和处理依赖缺口

- [ ] `rust/src/charon/directory.rs:83,99,101`：移除旧探测调用。换网时清理 Core 偏好和移动端自身的端点状态，保留任务取消、目录刷新与 Android 网络刚恢复时的处理。不要每隔几秒清全局缓存或固定探测无关站点。
- [ ] `rust/Cargo.toml` 当前指向相邻 Olympus 的本地 Core，并固定了 `=0.1.1`；迁移时须同步更新版本约束至 `0.2.0` 和锁文件。**另有独立阻塞**：`rust/src/timetable.rs:155` 使用 `classes_with_terms`，该方法来自 Olympus 工作区另一个未提交的 `service/campus.rs` 改动，不在 `3e9473c` 中。先与课表适配负责人确认该变更的交付提交，或在移动端明确兼容已提交 API。干净检出验证，不要把本机能编译当作交付完成，也不要丢失空周与无学期的区分。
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

- 提交快照：Core 默认特性 40 个单测、3 个文档测试通过；全特性 68 个单测、4 个文档测试通过；Clippy 通过。另有 5 个显式运行的基准套件。**不代表完整工作区可编译**，C1 是已确认的阻塞。
- 常开代理的 Mac：图书馆、评教首次 Auto 分别约 866 / 862 ms 到达 WebVPN 登录入口；校园网香橙派四个入口均走 Direct，未额外探测。均为匿名验证，非完整登录。慢代理本地模拟各 100 次，Mac / 香橙派 P99 约 845 / 827 ms。
- 复现入口：`xjtu-login-core/README.md` 的「选路基准」。`loopback`、`timeout`、`hedge` 只用本地环境；`anonymous`、`prewarm` 才会访问真实站点。批量采样只在本地做。
- Core 独立发布不代表上层已适配。消费者正式发版前仍需完成各自的编译验证和 Q1 真机验收。
