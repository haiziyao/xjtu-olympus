use std::fmt;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use ipnet::IpNet;
use proto::AtlasSecret;
use serde::Deserialize;

#[derive(Clone, Deserialize)]
pub struct AtlasConfig {
    #[serde(default = "default_listen_address", alias = "listen")]
    pub listen_address: SocketAddr,

    #[serde(default = "default_ttl")]
    pub ttl: u64,

    #[serde(default = "default_evict_interval")]
    pub evict_interval: u64,

    #[serde(default)]
    pub campus_cidrs: Vec<IpNet>,

    #[serde(default = "default_atlas_secret")]
    pub atlas_secret: AtlasSecret,

    #[serde(default)]
    pub trust_proxy_headers: bool,

    #[serde(default = "default_web_username")]
    pub web_username: String,

    #[serde(default = "default_web_password")]
    pub web_password: String,
}

impl fmt::Debug for AtlasConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AtlasConfig")
            .field("listen_address", &self.listen_address)
            .field("ttl", &self.ttl)
            .field("evict_interval", &self.evict_interval)
            .field("campus_cidrs", &self.campus_cidrs)
            .field("atlas_secret", &self.atlas_secret)
            .field("trust_proxy_headers", &self.trust_proxy_headers)
            .field("web_username", &self.web_username)
            .field("web_password", &"[REDACTED]")
            .finish()
    }
}

impl AtlasConfig {
    pub fn from_path(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("读取配置文件失败 ({})", path.display()))?;
        let config: Self = toml::from_str(&content).map_err(|err| {
            // TOML 错误及其 message 都可能含有配置原文，错误链中只保留位置。
            let path = path.display();
            let Some(prefix) = err.span().and_then(|span| content.get(..span.start)) else {
                return anyhow!("解析 TOML 配置文件失败 ({path})");
            };
            let line = prefix.matches('\n').count() + 1;
            let column = prefix.chars().rev().take_while(|&c| c != '\n').count() + 1;
            anyhow!("解析 TOML 配置文件失败 ({path}, 第 {line} 行第 {column} 列)")
        })?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        ensure!((1..=3600).contains(&self.ttl), "ttl 必须在 1..=3600 范围内");
        ensure!(
            (1..=self.ttl).contains(&self.evict_interval),
            "evict_interval 必须在 1..=ttl 范围内"
        );
        ensure!(
            !self.web_username.trim().is_empty(),
            "web_username 不能为空或纯空白"
        );
        ensure!(
            !self.web_password.trim().is_empty(),
            "web_password 不能为空或纯空白"
        );
        Ok(())
    }
}

fn default_listen_address() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 9000))
}

fn default_ttl() -> u64 {
    45
}

fn default_evict_interval() -> u64 {
    10
}

fn default_atlas_secret() -> AtlasSecret {
    AtlasSecret::try_new(proto::HEADER_ATLAS_SECRET).expect("default atlas_secret must be valid")
}

fn default_web_username() -> String {
    "atlas".to_string()
}

fn default_web_password() -> String {
    "atlas".to_string()
}
