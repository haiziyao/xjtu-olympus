//! Desktop overrides never edit the CLI profile or copy its credentials.
use super::{DEFAULT_ATLAS_URL, Discovery, atlas, configured_client};
use crate::{SERVICES, directory::SUFFIX};
use charon_core::atlas::{AtlasClient, Snapshot};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    env, fs,
    io::{self, Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

const OVERRIDE: &str = "desktop-atlas.toml";
const DEFAULT_PROFILE: &str = "desktop-default-atlas.toml";
const PRODUCTION: &str = "charon.toml";
const MAX_CONFIG: u64 = 256 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    address: String,
    secret: String,
}

impl Drop for Custom {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

fn config_dir() -> Result<PathBuf, String> {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(home)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|home| home.join(".config/xjtu-olympus"))
        .ok_or_else(|| "无法确定用户目录".into())
}

fn normalize(address: &str) -> Result<String, String> {
    let address = address.trim();
    let error = "请输入不含账号、查询参数和片段的 HTTPS 地址";
    if address.len() > 2048
        || address.contains(char::is_whitespace)
        || address.contains(['\\', '@'])
        || !address.to_ascii_lowercase().starts_with("https://")
    {
        return Err(error.into());
    }
    let url = Url::parse(address).map_err(|_| error)?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(error.into());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn read_config(path: &Path, private: bool) -> Result<Option<Zeroizing<String>>, String> {
    let error = "无法安全读取 Atlas 配置";
    let meta = match path.symlink_metadata() {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(error.into()),
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG {
        return Err(error.into());
    }
    #[cfg(unix)]
    if private && (meta.mode() & 0o077 != 0 || meta.nlink() != 1) {
        return Err("请将桌面 Atlas 配置权限设为 0600".into());
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut raw = Zeroizing::new(String::new());
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONFIG + 1).read_to_string(&mut raw))
        .map_err(|_| error)?;
    if raw.len() as u64 > MAX_CONFIG {
        return Err(error.into());
    }
    Ok(Some(raw))
}

fn custom(dir: &Path) -> Result<Option<Custom>, String> {
    let Some(raw) = read_config(&dir.join(OVERRIDE), true)? else {
        return Ok(None);
    };
    let mut custom: Custom = toml::from_str(&raw).map_err(|_| "桌面 Atlas 配置格式错误")?;
    custom.address = normalize(&custom.address)?;
    Ok(Some(custom))
}

fn custom_client(config: &Custom, dir: &Path) -> Result<AtlasClient, String> {
    let key = config.secret.trim();
    if config.address == DEFAULT_ATLAS_URL || key.is_empty() || key.len() > 4096 {
        return Err("自定义 Atlas 需要独立密钥".into());
    }
    for (file, private) in [(DEFAULT_PROFILE, true), (PRODUCTION, false)] {
        let Some(raw) = read_config(&dir.join(file), private)? else {
            continue;
        };
        let profile: Discovery = toml::from_str(&raw).map_err(|_| "无法核对原有 Atlas 配置")?;
        let original = Zeroizing::new(profile.atlas_secret);
        if original.trim() == key {
            return Err("自定义 Atlas 不能复用默认密钥".into());
        }
    }
    AtlasClient::new(&config.address, "prod", key).map_err(|_| "自定义 Atlas 配置无效".into())
}

fn client_in(dir: &Path) -> Result<AtlasClient, String> {
    match custom(dir)? {
        None => {
            let profile = match read_config(&dir.join(DEFAULT_PROFILE), true)? {
                Some(raw) => raw,
                None => read_config(&dir.join(PRODUCTION), false)?
                    .ok_or("请在设置的 Atlas 服务中填写默认服务密钥并保存")?,
            };
            atlas(&profile)
        }
        Some(config) => custom_client(&config, dir),
    }
}

pub(super) fn load_client() -> Result<AtlasClient, String> {
    client_in(&config_dir()?)
}

/// 读取当前 Atlas 基地址，不返回密钥。
pub fn atlas_address() -> Result<String, String> {
    let setting = custom(&config_dir()?)?;
    Ok(setting
        .as_ref()
        .map_or(DEFAULT_ATLAS_URL, |s| &s.address)
        .to_owned())
}

/// 自定义地址需显式提供独立密钥。恢复默认仅删除桌面覆盖文件。
pub fn save_atlas(address: &str, secret: &str) -> Result<(), String> {
    save_in(&config_dir()?, address, secret)
}

fn save_in(dir: &Path, address: &str, secret: &str) -> Result<(), String> {
    let address = normalize(address)?;
    let path = dir.join(OVERRIDE);
    if address == DEFAULT_ATLAS_URL {
        if !secret.trim().is_empty() {
            let mut profile = Discovery {
                atlas_url: address,
                group: "prod".into(),
                dns_zone: SUFFIX.into(),
                atlas_secret: secret.trim().into(),
            };
            let raw = toml::to_string(&profile).map(Zeroizing::new);
            profile.atlas_secret.zeroize();
            let raw = raw.map_err(|_| "无法编码 Atlas 设置")?;
            atlas(&raw)?;
            atomic_save(dir, &dir.join(DEFAULT_PROFILE), raw.as_bytes())
                .map_err(|_| "保存默认 Atlas 密钥失败")?;
        }
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法恢复默认 Atlas 地址".into()),
        };
    }
    let config = Custom {
        address,
        secret: secret.trim().into(),
    };
    custom_client(&config, dir)?;
    let raw = Zeroizing::new(toml::to_string(&config).map_err(|_| "无法编码 Atlas 设置")?);
    atomic_save(dir, &path, raw.as_bytes()).map_err(|_| "保存 Atlas 设置失败".into())
}

fn atomic_save(dir: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid config directory"));
    }
    let tmp = dir.join(format!(
        ".atlas-{}-{}.tmp",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&tmp)?;
    let write = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if write.is_err() {
        let _ = fs::remove_file(tmp);
    }
    write
}

/// Atlas 目录所报的健康实例，未发起网站请求。实际请求结果请使用请求日志。
#[derive(Debug, Clone)]
pub struct Site {
    pub domain: String,
    pub instances: usize,
    pub supported: bool,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    pub sites: Vec<Site>,
    pub direct: bool,
    /// 当前运行时允许转发的健康实例总数。
    pub instances: usize,
    pub ttl: u64,
}

fn summarize(snapshot: Snapshot) -> Catalog {
    let mut instances = 0;
    let mut sites = Vec::new();
    for (name, endpoints) in snapshot.services {
        let supported = SERVICES.contains(&name.as_str());
        let count = endpoints
            .iter()
            .filter(|ep| {
                matches!(ep.addr.ip(), IpAddr::V4(ip) if ip.octets()[0] == 10)
                    && ep.addr.port() != 0
            })
            .count();
        if supported {
            instances += count;
        }
        sites.push(Site {
            domain: format!("{name}.{SUFFIX}"),
            instances: count,
            supported,
        });
    }
    Catalog {
        sites,
        direct: snapshot.direct,
        instances,
        ttl: snapshot.ttl,
    }
}

/// 每次调用重新读取本地配置并取最新目录，不依赖日志推测在线状态。
pub async fn fetch_catalog() -> Result<Catalog, String> {
    configured_client()
        .await?
        .fetch(None)
        .await
        .map_err(|_| "获取 Atlas 服务目录失败")?
        .map(summarize)
        .ok_or_else(|| "Atlas 未返回服务目录".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use charon_core::atlas::Endpoint;

    const PROD: &str = "group='prod'\ndns_zone='hub.xjtu.cn'\natlas_secret='prod-key'\n";
    const CUSTOM: &str = "https://atlas.example.org";

    fn test_dir() -> PathBuf {
        env::temp_dir().join(format!(
            "atlas-desktop-{:?}-{}-{}",
            std::thread::current().id(),
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ))
    }

    #[test]
    fn custom_endpoints_require_https_without_embedded_credentials() {
        for address in [
            "http://localhost",
            "https://user:secret@example.org",
            "https://example.org?secret=unsafe",
            "https://example.org/#token",
            "https://example.org/\nsecret",
        ] {
            assert!(normalize(address).is_err());
        }
        assert_eq!(normalize("https://ATLAS.example.org:443/").unwrap(), CUSTOM);
    }

    #[test]
    fn saves_custom_configuration_and_resets_without_rewriting_profile() {
        let dir = test_dir();
        assert!(save_in(&dir, CUSTOM, "").is_err());
        assert!(!dir.exists());
        save_in(&dir, CUSTOM, "custom-key").unwrap();
        assert!(client_in(&dir).is_ok());
        let path = dir.join(OVERRIDE);
        #[cfg(unix)]
        {
            assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        }
        fs::write(dir.join(PRODUCTION), PROD).unwrap();
        assert!(save_in(&dir, CUSTOM, "  prod-key ").is_err());
        assert!(client_in(&dir).is_ok());
        assert!(!fs::read_to_string(&path).unwrap().contains("prod-key"));
        save_in(&dir, "https://second.example.org", "other-key").unwrap();
        assert_eq!(
            custom(&dir).unwrap().unwrap().address,
            "https://second.example.org"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        save_in(&dir, DEFAULT_ATLAS_URL, "").unwrap();
        assert!(client_in(&dir).is_ok());
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(dir.join(PRODUCTION)).unwrap(), PROD);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn desktop_can_bootstrap_default_without_cli_profile() {
        let dir = test_dir();
        assert!(client_in(&dir).is_err());
        save_in(&dir, DEFAULT_ATLAS_URL, "fresh-key").unwrap();
        assert!(client_in(&dir).is_ok());
        assert!(!dir.join(PRODUCTION).exists());
        assert!(save_in(&dir, CUSTOM, "fresh-key").is_err());
        save_in(&dir, CUSTOM, "different-key").unwrap();
        save_in(&dir, DEFAULT_ATLAS_URL, "").unwrap();
        assert!(client_in(&dir).is_ok());
        assert!(!dir.join(OVERRIDE).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rechecks_secret_after_profile_changes() {
        let dir = test_dir();
        save_in(&dir, CUSTOM, "other-key").unwrap();
        fs::write(dir.join(PRODUCTION), PROD.replace("prod-key", "other-key")).unwrap();
        assert!(client_in(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn catalog_counts_only_approved_instances_without_site_requests() {
        let one = Endpoint {
            addr: "10.2.3.4:8000".parse().unwrap(),
            https: false,
        };
        let two = Endpoint {
            addr: "10.2.3.4:8001".parse().unwrap(),
            https: false,
        };
        let local = Endpoint {
            addr: "127.0.0.1:80".parse().unwrap(),
            https: false,
        };
        let catalog = summarize(Snapshot {
            etag: None,
            direct: false,
            ttl: 30,
            services: [
                ("chat".into(), vec![one, two, local]),
                ("unapproved".into(), vec![one]),
            ]
            .into(),
        });
        assert_eq!(catalog.instances, 2);
        assert_eq!(catalog.sites.len(), 2);
        assert_eq!(catalog.sites[0].domain, "chat.hub.xjtu.cn");
        assert_eq!(catalog.sites[0].instances, 2);
        assert!(!catalog.sites[1].supported);
        assert!(!catalog.direct);
    }
}
