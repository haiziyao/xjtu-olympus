use std::net::Ipv4Addr;
use std::time::Duration;

pub const DEFAULT_ATLAS_URL: &str = "https://atlas.xjtu-launcher.cn";
pub const DEFAULT_WEBVPN_ORIGIN: &str = "https://webvpn.xjtu.edu.cn";
pub const DEFAULT_DNS_ZONE: &str = "hub.xjtu.cn";
pub const DEFAULT_DNS_PORT: u16 = 15353;
pub const DEFAULT_HTTP_PORT: u16 = 8080;
pub const FERRY_LOOPBACK_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 254, 1);

#[derive(Debug, Clone)]
pub struct DnsConfig {
    /// 私有 DNS 根域（不带末尾点），默认 "hub.xjtu.cn"（开发可改为 "hub.olympus.test"）
    pub zone: String,
    /// 本地私有 DNS UDP 监听地址，默认 127.0.0.1
    pub listen_ip: Ipv4Addr,
    /// 本地私有 DNS UDP 监听端口（非特权端口，默认 15353）
    pub listen_port: u16,
    /// 校外摆渡模式下 DNS 返回的本机回环地址，默认 127.0.0.1
    pub ferry_ip: Ipv4Addr,
    /// 返回给操作系统的 DNS 记录 TTL（秒），默认 15s
    pub record_ttl_secs: u32,
    /// 向 Atlas 同步 /api/v1/nodes 的周期，默认 15s
    pub sync_interval: Duration,
    /// Atlas 暂时不可达时保留旧快照的宽限期，默认 180s
    pub stale_grace: Duration,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            zone: DEFAULT_DNS_ZONE.to_string(),
            listen_ip: Ipv4Addr::LOCALHOST,
            listen_port: DEFAULT_DNS_PORT,
            ferry_ip: Ipv4Addr::LOCALHOST,
            record_ttl_secs: 15,
            sync_interval: Duration::from_secs(15),
            stale_grace: Duration::from_secs(180),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CharonConfig {
    pub atlas_url: String,
    /// 请求 Atlas `/api/v1/*` 时携带的内部识别请求头值（对应 `X-XJTU-Atlas-Secret`）
    pub atlas_secret: String,
    pub group: String,
    pub webvpn_origin: String,
    pub direct_timeout: Duration,
    pub webvpn_timeout: Duration,
    pub route_cache_ttl: Duration,
    pub direct_fail_cooldown: Duration,
    pub dns: DnsConfig,
}

impl Default for CharonConfig {
    fn default() -> Self {
        Self {
            atlas_url: DEFAULT_ATLAS_URL.to_string(),
            atlas_secret: proto::default_atlas_header(),
            group: proto::DEFAULT_GROUP.to_owned(),
            webvpn_origin: DEFAULT_WEBVPN_ORIGIN.to_string(),
            direct_timeout: Duration::from_millis(800),
            webvpn_timeout: Duration::from_secs(15),
            route_cache_ttl: Duration::from_secs(30),
            direct_fail_cooldown: Duration::from_secs(60),
            dns: DnsConfig::default(),
        }
    }
}

impl CharonConfig {
    pub fn with_atlas_url(mut self, url: impl Into<String>) -> Self {
        self.atlas_url = url.into().trim().trim_end_matches('/').to_string();
        self
    }

    pub fn with_atlas_secret(mut self, secret: impl Into<String>) -> Self {
        self.atlas_secret = secret.into().trim().to_string();
        self
    }

    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    pub fn with_dns_zone(mut self, zone: impl Into<String>) -> Self {
        self.dns.zone = zone
            .into()
            .trim()
            .trim_matches('.')
            .to_ascii_lowercase();
        self
    }
}
