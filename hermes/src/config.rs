use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use proto::Protocol;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct HermesConfig {
    #[serde(default = "proto::default_group")]
    pub group: String,
    pub node_id: String,
    pub atlas_url: String,
    #[serde(default = "proto::default_atlas_header")]
    pub atlas_secret: String,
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

#[derive(Debug, Clone, Deserialize)]
pub struct ServiceConfig {
    pub name: String,
    pub protocol: Protocol,
    pub port: u16,
    #[serde(default)]
    pub health_check: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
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
        let mut cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("解析 TOML 配置失败: {}", path.display()))?;

        if cfg.node_id.trim().is_empty() {
            bail!("node_id 不能为空");
        }
        cfg.atlas_url = cfg.atlas_url.trim().trim_end_matches('/').to_string();
        if cfg.atlas_url.is_empty() {
            bail!("atlas_url 不能为空");
        }
        if cfg.atlas_secret.trim().is_empty() {
            bail!("atlas_secret 不能为空");
        }
        if cfg.heartbeat_interval == 0 {
            bail!("heartbeat_interval 必须大于 0");
        }
        if cfg.health_check_timeout_ms == 0 {
            bail!("health_check_timeout_ms 必须大于 0");
        }

        Ok(cfg)
    }
}

fn default_heartbeat_interval() -> u64 {
    15
}

fn default_health_check_timeout_ms() -> u64 {
    1500
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_example_toml() {
        let cfg = HermesConfig::from_path(Path::new("hermes.example.toml"))
            .expect("解析 hermes.example.toml 失败");
        assert_eq!(cfg.group, proto::DEFAULT_GROUP);
        assert_eq!(cfg.node_id, "orangepi-1");
        assert_eq!(cfg.atlas_url, "https://atlas.xjtu-launcher.cn");
        assert_eq!(cfg.heartbeat_interval, 15);
        assert_eq!(cfg.health_check_timeout_ms, 1500);
        assert_eq!(cfg.campus_interface.as_deref(), Some("wlan0"));
        assert_eq!(cfg.services.len(), 1);
        assert_eq!(cfg.services[0].name, "community-api");
        assert_eq!(cfg.services[0].port, 8080);
    }
}
