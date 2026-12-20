//! `charon` v0.0.0 —— 西交生态两层智能接入内核（Layer 1 私有 Split DNS + Layer 2 按 Host 透明路由摆渡）。

pub mod auth;
pub mod cache;
pub mod client;
pub mod config;
pub mod dns;
pub mod error;
pub mod platform;
pub mod preflight;
pub mod proxy;
pub mod tls;
pub mod transport;
pub mod user_config;

pub use auth::{CaptchaChallenge, LoginOutcome};
pub use client::CharonClient;
pub use config::{
    CharonConfig, DEFAULT_ATLAS_URL, DEFAULT_DNS_PORT, DEFAULT_DNS_ZONE, DEFAULT_HTTP_PORT,
    DEFAULT_WEBVPN_ORIGIN, DnsConfig, FERRY_LOOPBACK_IP,
};
pub use dns::{AtlasSyncer, DynamicDnsRegistry, PrivateDnsServer};
pub use error::CharonError;
pub use proxy::{build_ferry_router, build_proxy_router};
pub use transport::webvpn::{WEBVPN_KEY, decode_webvpn_url, encode_webvpn_url};
pub use transport::{CharonRequest, CharonResponse, RouteChannel};
pub use user_config::UserConfig;
