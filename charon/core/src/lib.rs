#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod zone;

pub use zone::{Lookup, WebZone, WebZones, ZoneError};

#[cfg(feature = "dns")]
mod dns;
#[cfg(feature = "dns")]
pub use dns::DnsResponder;

#[cfg(feature = "dns-server")]
mod server;
#[cfg(feature = "dns-server")]
pub use server::DnsServer;

#[cfg(feature = "proxy")]
mod proxy;
#[cfg(feature = "proxy")]
pub use proxy::WebProxy;

#[cfg(feature = "https")]
mod https;
#[cfg(feature = "https")]
pub use https::serve_https;

#[cfg(feature = "atlas")]
pub mod atlas;
