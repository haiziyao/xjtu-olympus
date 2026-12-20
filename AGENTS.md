# Olympus 项目交接

处理 Charon 或 xjtu-login-core 时，先读本机交接文档 `~/Developer/Task_List/xjtu-olympus/03-Login-Core-实现交接.md`（若存在）。

- 登录实验阶段已结束。用户已理解 CAS、WebVPN 和站点会话，下一阶段直接进行工程设计、实现与验证。除非用户要求，不再逐条请求授课。
- 当前实现起点为本工作区的 `xjtu-login-core/`。`login-try/` 是实验，旁边的 `../XJTU-Login-Core/` 是同名旧仓库，勿混淆。
- 优先保证 Rust 代码格式、清晰的模块与依赖边界、并发会话隔离和可测试性。目标为独立发布到 crates.io，消费者通过版本号依赖。实际发布另需授权。
- 保留现有工作区改动。交接中的架构建议尚待决策，不要当作用户已经批准的 API 或迁仓方案。
