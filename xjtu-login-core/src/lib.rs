//! 默认 Auto，按需建立认证会话。调用者提供账号和密码。
//!
//! ```no_run
//! use xjtu_login_core::{Account, AccountContext, endpoints};
//! # async fn example(username: &str, password: String) -> Result<(), Box<dyn std::error::Error>> {
//! let account = Account::new(username, password)?;
//! let me = AccountContext::new(account)?.get(endpoints::LMS_PROFILE).send_json().await?;
//! # Ok(())
//! # }
//! ```
//!
//! 西交账号与会话。创建上下文、识别站点和查询状态均不触发网络访问。
//!
//! ```
//! use xjtu_login_core::{AccessMode, Account, AccountContext, AuthState, Service};
//!
//! let account = Account::new("student", "example".to_owned())?;
//! let ctx = AccountContext::new(account)?;
//! let another = ctx.clone();
//! assert_eq!(another.username(), "student");
//! assert_eq!(ctx.auth_state(AccessMode::Direct, Service::Lms), AuthState::Uninitialized);
//! another.forget_password();
//! ctx.clear_session(AccessMode::WebVpn)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod account;
mod context;
mod device;
pub use device::derive_visitor_id;
mod session;

pub use account::{Account, AccountError};
pub use context::{AccountContext, AccountContextBuilder, ContextError};
pub use session::{AccessMode, AuthState, Service};

mod auth;
pub mod endpoints;
mod http;
mod request;
mod routing;
mod webvpn;
pub use http::{Error, Result};
pub use request::{AccessPolicy, RequestBuilder, Requester};
pub use reqwest::{Method, Response};
pub use routing::RouteTarget;
pub use serde_json::Value;

pub use auth::challenge::{Answer, Challenge};

/// 将响应的 Location 还原为逻辑地址。调用者需先检查目标站点，再决定是否跟随。
pub fn redirect_target(response: &Response) -> Result<url::Url> {
    webvpn::decode(&http::location(response)?)
}

pub use auth::site::{SsoGrant, SsoSite};

/// 还原 WebVPN 代理的链接。调用方仍须按自己允许的目标列表校验结果。
pub fn logical_url(url: &url::Url) -> Result<url::Url> {
    webvpn::decode(url)
}

#[cfg(feature = "service")]
pub mod service;
