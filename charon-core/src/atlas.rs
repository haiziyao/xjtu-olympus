//! Atlas v1 服务发现。只获取目录，连接目标的网络范围和通道由调用方决定。
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, ErrorKind},
    net::{IpAddr, SocketAddr},
    num::NonZeroU16,
    time::Duration,
};

use reqwest::{
    Client, StatusCode, Url,
    header::{ETAG, HeaderValue, IF_NONE_MATCH},
    redirect,
};
use serde::Deserialize;

const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Endpoint {
    pub addr: SocketAddr,
    pub https: bool,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub etag: Option<String>,
    pub ttl: u64,
    /// 仅在 Atlas 明确建议直连时为 true。
    pub direct: bool,
    /// 键为服务标签（不含域名后缀），仅保留健康的 HTTP(S) 实例。
    pub services: BTreeMap<String, Vec<Endpoint>>,
}

#[derive(Clone)]
pub struct AtlasClient {
    client: Client,
    url: Url,
    group: String,
    secret: HeaderValue,
}

fn valid_label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl AtlasClient {
    /// 接受 HTTPS 基地址（可带路径前缀）或本机回环 IP 的 HTTP 测试地址。
    pub fn new(base: &str, group: &str, secret: &str) -> io::Result<Self> {
        let invalid = || io::Error::new(ErrorKind::InvalidInput, "Atlas 配置无效");
        let mut url = Url::parse(base).map_err(|_| invalid())?;
        let local = url
            .host_str()
            .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !(url.scheme() == "https" || (url.scheme() == "http" && local))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !valid_label(group)
            || secret.trim().is_empty()
            || !secret.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            return Err(invalid());
        }
        let group = group.to_ascii_lowercase();
        url.path_segments_mut()
            .map_err(|_| invalid())?
            .pop_if_empty()
            .extend(["api", "v1", "nodes"]);
        url.query_pairs_mut().append_pair("group", &group);
        let mut secret = HeaderValue::from_str(secret.trim()).map_err(|_| invalid())?;
        secret.set_sensitive(true);
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| io::Error::other("Atlas 客户端初始化失败"))?;
        Ok(Self {
            client,
            url,
            group,
            secret,
        })
    }

    /// 条件查询。仅在已有 ETag 且收到 304 时返回 None，错误不能视为空目录。
    pub async fn fetch(&self, etag: Option<&str>) -> io::Result<Option<Snapshot>> {
        let mut request = self
            .client
            .get(self.url.clone())
            .header("X-XJTU-Atlas-Secret", self.secret.clone());
        if let Some(tag) = etag {
            request = request.header(IF_NONE_MATCH, tag);
        }
        let mut response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                io::Error::new(ErrorKind::TimedOut, "Atlas 请求超时")
            } else {
                io::Error::other("Atlas 请求失败")
            }
        })?;
        match response.status() {
            StatusCode::NOT_MODIFIED if etag.is_some() => return Ok(None),
            StatusCode::OK => {}
            status => return Err(io::Error::other(format!("Atlas HTTP {}", status.as_u16()))),
        }
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let too_large = || io::Error::new(ErrorKind::InvalidData, "Atlas 目录超出上限");
        if response
            .content_length()
            .is_some_and(|len| len > LIMIT as u64)
        {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| io::Error::other("Atlas 读取失败"))?
        {
            if chunk.len() > LIMIT - bytes.len() {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        let payload: Directory = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "Atlas 目录格式错误"))?;
        payload.snapshot(&self.group, etag).map(Some)
    }
}

#[derive(Deserialize)]
struct Directory {
    #[serde(default)]
    ttl: u64,
    request_advice: Option<String>,
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    #[serde(default = "default_group")]
    group: String,
    campus_ip: IpAddr,
    services: Vec<Service>,
}

fn default_group() -> String {
    "test".into()
}

#[derive(Deserialize)]
struct Service {
    service_name: String,
    protocol: String,
    port: NonZeroU16,
    healthy: bool,
}

impl Directory {
    fn snapshot(self, group: &str, etag: Option<String>) -> io::Result<Snapshot> {
        let mut routes = BTreeMap::<String, BTreeSet<Endpoint>>::new();
        for node in self.nodes {
            if !node.group.eq_ignore_ascii_case(group) {
                continue;
            }
            for service in node.services {
                if !service.healthy {
                    continue;
                }
                let https = match service.protocol.as_str() {
                    "https" => true,
                    "http" => false,
                    _ => continue,
                };
                if !valid_label(&service.service_name) {
                    return Err(io::Error::new(ErrorKind::InvalidData, "Atlas 服务名无效"));
                }
                routes
                    .entry(service.service_name.to_ascii_lowercase())
                    .or_default()
                    .insert(Endpoint {
                        addr: SocketAddr::new(node.campus_ip, service.port.get()),
                        https,
                    });
            }
        }
        Ok(Snapshot {
            etag,
            ttl: self.ttl,
            direct: self.request_advice.as_deref() == Some("direct"),
            services: routes
                .into_iter()
                .map(|(name, endpoints)| (name, endpoints.into_iter().collect()))
                .collect(),
        })
    }
}
