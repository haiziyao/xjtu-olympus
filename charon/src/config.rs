use std::time::Duration;

pub const DEFAULT_ATLAS_URL: &str = "https://atlas.xjtu-launcher.cn";
pub const DEFAULT_WEBVPN_ORIGIN: &str = "https://webvpn.xjtu.edu.cn";

#[derive(Debug, Clone)]
pub struct CharonConfig {
    pub atlas_url: String,
    pub group: String,
    pub webvpn_origin: String,
    pub direct_timeout: Duration,
    pub webvpn_timeout: Duration,
    pub route_cache_ttl: Duration,
    pub direct_fail_cooldown: Duration,
}

impl Default for CharonConfig {
    fn default() -> Self {
        Self {
            atlas_url: DEFAULT_ATLAS_URL.to_string(),
            group: proto::default_group(),
            webvpn_origin: DEFAULT_WEBVPN_ORIGIN.to_string(),
            direct_timeout: Duration::from_millis(800),
            webvpn_timeout: Duration::from_secs(15),
            route_cache_ttl: Duration::from_secs(30),
            direct_fail_cooldown: Duration::from_secs(60),
        }
    }
}

impl CharonConfig {
    pub fn with_atlas_url(mut self, url: impl Into<String>) -> Self {
        self.atlas_url = url.into().trim().trim_end_matches('/').to_string();
        self
    }

    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }
}
