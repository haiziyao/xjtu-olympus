use std::net::Ipv4Addr;
use std::path::Path;
use std::{fmt, fs};

use anyhow::{Context, Result, anyhow, ensure};
use proto::{
    AtlasSecret, GroupName, HeartbeatError, HeartbeatRequest, LocalService, NodeId, Protocol,
    ServiceName, ServicePort,
};
use reqwest::Url;
use serde::{Deserialize, Deserializer, de};

#[derive(Deserialize)]
pub struct HermesConfig {
    #[serde(default)]
    pub group: GroupName,
    pub node_id: NodeId,
    #[serde(deserialize_with = "deserialize_atlas_url")]
    pub atlas_url: Url,
    #[serde(default)]
    pub atlas_secret: AtlasSecret,
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval: u64,
    #[serde(default = "default_health_check_timeout_ms")]
    pub health_check_timeout_ms: u64,
    #[serde(default)]
    pub campus_interface: Option<String>,
    #[serde(default)]
    pub services: Vec<ServiceConfig>,
    /// v0.2 反向隧道预留字段
    #[serde(default)]
    #[allow(dead_code)]
    pub tunnels: Vec<TunnelConfig>,
}

impl fmt::Debug for HermesConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // URL、探活地址及预留的隧道配置也可能包含凭据。
        f.debug_struct("HermesConfig")
            .field("group", &self.group)
            .field("node_id", &self.node_id)
            .field("atlas_secret", &self.atlas_secret)
            .field("service_count", &self.services.len())
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
pub struct ServiceConfig {
    pub name: ServiceName,
    pub protocol: Protocol,
    pub port: ServicePort,
    #[serde(default, deserialize_with = "deserialize_health_check")]
    pub health_check: Option<Url>,
}

impl ServiceConfig {
    pub fn local_service(&self, healthy: bool) -> LocalService {
        LocalService {
            service_name: self.name.clone(),
            protocol: self.protocol,
            port: self.port,
            healthy,
        }
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
pub struct TunnelConfig {
    pub name: String,
    pub local_addr: String,
    pub remote_port: u16,
}

impl HermesConfig {
    pub fn from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
        let cfg: Self = toml::from_str(&raw).map_err(|err| {
            // TOML 错误和 message 都可能带出密钥，只保留文件位置。
            let path = path.display();
            let Some(prefix) = err.span().and_then(|span| raw.get(..span.start)) else {
                return anyhow!("解析 TOML 配置失败 ({path})");
            };
            let line = prefix.matches('\n').count() + 1;
            let column = prefix.chars().rev().take_while(|&c| c != '\n').count() + 1;
            anyhow!("解析 TOML 配置失败 ({path}, 第 {line} 行第 {column} 列)")
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.atlas_url.query().is_none() && self.atlas_url.fragment().is_none(),
            "atlas_url 必须是无查询参数和片段的基础地址"
        );
        ensure!(self.heartbeat_interval > 0, "heartbeat_interval 必须大于 0");
        ensure!(
            self.health_check_timeout_ms > 0,
            "health_check_timeout_ms 必须大于 0"
        );

        // 协议只校验服务列表，启动时无需依赖网卡或执行真实探活。
        HeartbeatRequest {
            group: self.group.clone(),
            node_id: self.node_id.clone(),
            campus_ip: Ipv4Addr::UNSPECIFIED.into(),
            services: self
                .services
                .iter()
                .map(|s| s.local_service(false))
                .collect(),
            timestamp: 0,
        }
        .validate()
        .map_err(|err| match err {
            HeartbeatError::TooManyServices { max, .. } => anyhow!("services 不能超过 {max} 项"),
            HeartbeatError::DuplicateService(_) => anyhow!("services 中的 name 不能重复"),
        })
    }
}

fn http_url<E: de::Error>(input: &str) -> Result<Url, E> {
    let url = Url::parse(input.trim()).map_err(E::custom)?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(E::custom("需要 HTTP 或 HTTPS 地址"));
    }
    Ok(url)
}

fn deserialize_atlas_url<'de, D: Deserializer<'de>>(de: D) -> Result<Url, D::Error> {
    http_url(&String::deserialize(de)?)
}

fn deserialize_health_check<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Url>, D::Error> {
    let value = String::deserialize(de)?;
    if value.trim().is_empty() {
        return Ok(None);
    }
    http_url(&value).map(Some)
}

fn default_heartbeat_interval() -> u64 {
    15
}

fn default_health_check_timeout_ms() -> u64 {
    1500
}
