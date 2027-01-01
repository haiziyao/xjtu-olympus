# xjtu-charon-transport

根据 Atlas 提供的校内端点选择直连或 WebVPN，使用 Login Core 的账号会话转发 Axum 请求。由应用负责选择可信端点、管理账号与监听端口。

## 在应用中接入

Cargo 包名为 `xjtu-charon-transport`，Rust 代码中使用 `charon_transport`。

```toml
[dependencies]
xjtu-charon-transport = "0.1.0"
xjtu-charon-core = { version = "0.1.0", features = ["atlas"] }
xjtu-login-core = "0.3.1"
axum = "0.8"
```

为同一代理实例复用一个 `Selector`，让后续请求沿用该端点的网络状态。以下示例传入一个已初始化的账号上下文和一个经应用校验的端点。若需处理多个已知主机间的跳转，向 `forward` 传入对应的端点和主机名列表。

```rust
use axum::{extract::Request, response::Response};
use charon_core::atlas::Endpoint;
use charon_transport::{ForwardError, Selector, forward};
use xjtu_login_core::AccountContext;

async fn relay(
    account: &AccountContext,
    endpoint: Endpoint,
    selector: &Selector,
    request: Request,
) -> Result<Response, ForwardError> {
    forward(account, endpoint, selector, request, &[], |_, _| {}).await
}
```

## 转发行为

- 只接受 `10.0.0.0/8` 范围内的 IPv4 地址和非零端口。
- 仅在直连出现传输故障时对无正文的 GET 或 HEAD 尝试一次 WebVPN 回退。写请求、带正文请求和认证失败不会自动重放。
- `CatalogDirectTimeout` 仅对应用明确标记的 OpenLife 目录请求限制直连等待时间，超时后由调用者决定下一步操作。

## 许可

遵循 [MITNC-1.0](LICENSE)。禁止 Anthropic 及第 2 条所列主体使用。分发和衍生作品须保留版权声明、许可声明及第 2 条的限制。
