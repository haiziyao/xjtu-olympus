pub mod direct;
pub mod webvpn;

use std::fmt;

use reqwest::Method;

/// 本次请求实际命中的传输通道
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteChannel {
    Direct,
    WebVpn,
}

impl fmt::Display for RouteChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct => f.write_str("direct"),
            Self::WebVpn => f.write_str("webvpn"),
        }
    }
}

/// 统一的 Charon 上层请求结构
#[derive(Debug, Clone)]
pub struct CharonRequest {
    pub method: Method,
    /// 相对路径与查询参数，如 "/health" 或 "/api/me?foo=1"
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl CharonRequest {
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            path: normalize_path(path.into()),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: normalize_path(path.into()),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = Some(body);
        self
    }
}

fn normalize_path(path: String) -> String {
    if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    }
}

/// 统一的 Charon 响应结构
#[derive(Debug, Clone)]
pub struct CharonResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub channel: RouteChannel,
    pub target_url: String,
    pub node_id: Option<String>,
}

impl CharonResponse {
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}
