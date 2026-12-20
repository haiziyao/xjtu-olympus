use std::fmt;

use nutype::nutype;
use serde::{Deserialize, Serialize};

/// RFC 1123 DNS 标签（Hostname Label）校验：
fn is_valid_dns_label(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// HTTP Header 值合法字符
fn is_valid_header_secret(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, 0x20..=0x7E))
}

/// 服务分组名（符合 RFC 1123 DNS 标签，默认 "test"）
#[nutype(
    sanitize(trim, lowercase),
    validate(predicate = is_valid_dns_label),
    default = "test",
    derive(
        Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash,
        Display, AsRef, Borrow, Deref, FromStr, TryFrom, Default,
        Serialize, Deserialize
    )
)]
pub struct GroupName(String);

/// 节点标识（符合 RFC 1123 DNS 标签，如 "orangepi-1"）
#[nutype(
    sanitize(trim, lowercase),
    validate(predicate = is_valid_dns_label),
    derive(
        Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash,
        Display, AsRef, Borrow, Deref, FromStr, TryFrom,
        Serialize, Deserialize
    )
)]
pub struct NodeId(String);

/// 服务名称（符合 RFC 1123 DNS 标签，如 "community-api"）
/// 与 NodeId 故意拆成独立类型，避免 (GroupName, ServiceName) / (GroupName, NodeId) 传反
#[nutype(
    sanitize(trim, lowercase),
    validate(predicate = is_valid_dns_label),
    derive(
        Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash,
        Display, AsRef, Borrow, Deref, FromStr, TryFrom,
        Serialize, Deserialize
    )
)]
pub struct ServiceName(String);

/// Atlas 共享密钥：区分大小写（不 lowercase）、禁止控制字符、不自动派生 Debug/Display/Deref
#[nutype(
    sanitize(trim),
    validate(predicate = is_valid_header_secret),
    derive(Clone, PartialEq, Eq, FromStr, TryFrom, AsRef, Serialize, Deserialize)
)]
pub struct AtlasSecret(String);

impl Default for AtlasSecret {
    fn default() -> Self {
        Self::try_new(crate::HEADER_ATLAS_SECRET).expect("valid default Atlas header")
    }
}

impl AtlasSecret {
    /// 仅在构造请求头或鉴权比对时显式暴露明文，方便代码审查追踪
    pub fn expose(&self) -> &str {
        self.as_ref()
    }
}

impl fmt::Debug for AtlasSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AtlasSecret([REDACTED])")
    }
}

/// 服务监听端口（1..=65535，禁止 0 端口）
#[nutype(
    validate(greater_or_equal = 1),
    derive(
        Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash,
        Display, FromStr, TryFrom, Serialize, Deserialize
    )
)]
pub struct ServicePort(u16);

/// 请求协议
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Http,
    Https,
    Tcp,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Tcp => "tcp",
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 云端给消费端的请求方式建议
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAdvice {
    Direct,
    #[default]
    Proxy,
}

/// hermes 上报的本机单个服务实例
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalService {
    pub service_name: ServiceName,
    pub protocol: Protocol,
    pub port: ServicePort,
    pub healthy: bool,
}
