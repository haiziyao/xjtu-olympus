use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use ipnet::IpNet;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct AtlasConfig {
    #[serde(default = "default_listen_address", alias = "listen")]
    pub listen_address: String,
    #[serde(default = "default_ttl")]
    pub ttl: u64,
    #[serde(default = "default_evict_interval")]
    pub evict_interval: u64,
    #[serde(default)]
    pub campus_cidrs: Vec<String>,
    #[serde(default = "default_atlas_secret")]
    pub atlas_secret: String,
    #[serde(default)]
    pub trust_proxy_headers: bool,
    #[serde(default = "default_web_username")]
    pub web_username: String,
    #[serde(default = "default_web_password")]
    pub web_password: String,
}


impl AtlasConfig{
    pub fn from_path(path:&Path) -> Result<Self>{
        let file = fs::read_to_string(path).with_context(|| format!("读取配置文件失败: {}", path.display()))?;
        let config:AtlasConfig = toml::from_str(&file).with_context(||format!("Bad str cannot be convert to be Config:{file}"))?;
        if config.ttl == 0  {bail!("ttl must bigger than 0")};
        if config.evict_interval == 0 {bail!("evict_interval must bigger than 0")};
        if config.web_username.trim().is_empty() {
            bail!("web_username 不能为空");
        }
        if config.web_password.trim().is_empty() {
            bail!("web_password 不能为空");
        }
        Ok(config)
        
    }

    pub fn parse_campus_nets(&self) -> Result<Vec<IpNet>>{
        self.campus_cidrs.iter()
            .map(|cidr| cidr.parse::<IpNet>().with_context(||format!("Bad campus_cidr config:{cidr}")))
            .collect()
    }
}


fn default_listen_address() -> String {
    "127.0.0.1:9000".to_string()
}

fn default_ttl() -> u64 {
    45
}

fn default_evict_interval() -> u64 {
    10
}

fn default_atlas_secret() -> String{
    "X-XJTU-Atlas-Secret".to_string()
}

fn default_web_username() -> String {
    "atlas".to_string()
}

fn default_web_password() -> String {
    "atlas".to_string()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_toml_to_config() {
        let config = AtlasConfig::from_path(Path::new("atlas.example.toml"))
            .expect("解析 atlas.example.toml 失败");
        assert_eq!(config.listen_address, "127.0.0.1:9000");
        assert_eq!(config.ttl, 45);
        assert_eq!(config.evict_interval, 10);
        assert!(config.trust_proxy_headers);
        assert_eq!(config.web_username, "atlas");
        assert_eq!(config.web_password, "atlas");
        assert_eq!(config.parse_campus_nets().unwrap().len(), 1);
    }

    #[test]
    fn reject_invalid_cidr() {
        let cfg = AtlasConfig {
            listen_address: default_listen_address(),
            ttl: 45,
            evict_interval: 10,
            campus_cidrs: vec!["not-a-cidr".into()],
            atlas_secret: default_atlas_secret(),
            trust_proxy_headers: false,
            web_username: default_web_username(),
            web_password: default_web_password(),
        };
        assert!(cfg.parse_campus_nets().is_err());
    }
}






