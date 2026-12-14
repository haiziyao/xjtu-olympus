//! Charon 本地持久化用户配置（默认 `~/.config/xjtu-olympus/charon.toml`，权限 0600）。

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{DEFAULT_ATLAS_URL, DEFAULT_DNS_ZONE};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserConfig {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_atlas_url")]
    pub atlas_url: String,
    #[serde(default = "default_group")]
    pub group: String,
    #[serde(default = "default_dns_zone")]
    pub dns_zone: String,
    #[serde(default)]
    pub autostart: bool,
}

fn default_atlas_url() -> String {
    DEFAULT_ATLAS_URL.to_string()
}

fn default_group() -> String {
    "prod".to_string()
}

fn default_dns_zone() -> String {
    DEFAULT_DNS_ZONE.to_string()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            username: String::new(),
            password: String::new(),
            atlas_url: default_atlas_url(),
            group: default_group(),
            dns_zone: default_dns_zone(),
            autostart: false,
        }
    }
}

pub fn config_file_path() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(".config")
        .join("xjtu-olympus")
        .join("charon.toml")
}

impl UserConfig {
    pub fn load_or_default() -> Self {
        let path = config_file_path();
        match fs::read_to_string(&path) {
            Ok(raw) => toml::from_str::<UserConfig>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_toml_serialization() {
        let cfg = UserConfig {
            username: "stu001".into(),
            password: "secret".into(),
            atlas_url: "https://atlas.xjtu-launcher.cn".into(),
            group: "prod".into(),
            dns_zone: "hub.xjtu.cn".into(),
            autostart: true,
        };
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: UserConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(cfg, decoded);
    }
}
