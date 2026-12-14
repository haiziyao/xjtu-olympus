//! `charon` v0.0.0 —— 西交生态统一传输与智能路由内核。
//!
//! - 封装西交统一身份认证（CAS）→ WebVPN 登录与会话校验；
//! - 对接 `atlas` 路由发现（支持 `group` 分组、短期缓存与直连失败冷却）；
//! - 封装交大 WebVPN (AES-128-CFB) URL 编解码；
//! - 同时提供自动无感降级（`request_auto`）、显式直连（`request_direct`）与显式 WebVPN（`request_webvpn`）三套访问接口，
//!   并附带无界面本地反向摆渡服务（`proxy`）与可选 Slint 轻量桌面界面（`--features gui`）。

pub mod auth;
pub mod cache;
pub mod client;
pub mod config;
pub mod error;
pub mod proxy;
pub mod transport;

pub use client::CharonClient;
pub use config::{CharonConfig, DEFAULT_ATLAS_URL, DEFAULT_WEBVPN_ORIGIN};
pub use error::CharonError;
pub use proxy::build_proxy_router;
pub use transport::webvpn::{WEBVPN_KEY, decode_webvpn_url, encode_webvpn_url};
pub use transport::{CharonRequest, CharonResponse, RouteChannel};
