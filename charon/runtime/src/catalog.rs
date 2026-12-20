//! Desktop overrides never edit the CLI profile or copy its credentials.
use super::{DEFAULT_ATLAS_URL, configured_client};
use crate::directory::SUFFIX;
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
use zeroize::Zeroizing;

const OVERRIDE: &str = "desktop-atlas.toml";
const MAX_CONFIG: u64 = 256 * 1024;

#[derive(Deserialize, Serialize)]
// Older files also contain a secret. Deserialize only the address.
struct Custom {
    address: String,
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

fn read_config(path: &Path) -> Result<Option<Zeroizing<String>>, String> {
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
    if meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err("请将桌面 Atlas 配置权限设为 0600".into());
    }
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
    let Some(raw) = read_config(&dir.join(OVERRIDE))? else {
        return Ok(None);
    };
    let mut custom: Custom = toml::from_str(&raw).map_err(|_| "桌面 Atlas 配置格式错误")?;
    custom.address = normalize(&custom.address)?;
    Ok(Some(custom))
}

fn client_in(dir: &Path) -> Result<AtlasClient, String> {
    AtlasClient::new(&address_in(dir)?, "prod").map_err(|_| "Atlas 配置无效".into())
}

pub(super) fn load_client() -> Result<AtlasClient, String> {
    client_in(&config_dir()?)
}

fn address_in(dir: &Path) -> Result<String, String> {
    Ok(custom(dir)?.map_or_else(|| DEFAULT_ATLAS_URL.to_owned(), |s| s.address))
}

pub fn atlas_address() -> Result<String, String> {
    address_in(&config_dir()?)
}

/// 恢复默认只删除桌面地址覆盖文件，保留 CLI 配置。
pub fn save_atlas(address: &str) -> Result<(), String> {
    save_in(&config_dir()?, address)
}

fn save_in(dir: &Path, address: &str) -> Result<(), String> {
    let address = normalize(address)?;
    let path = dir.join(OVERRIDE);
    if address == DEFAULT_ATLAS_URL {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("无法恢复默认 Atlas 地址".into()),
        };
    }
    AtlasClient::new(&address, "prod").map_err(|_| "Atlas 配置无效")?;
    let config = Custom { address };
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

pub(super) fn summarize(snapshot: &Snapshot) -> Catalog {
    let mut instances = 0;
    let mut sites = Vec::new();
    for (name, endpoints) in &snapshot.services {
        let count = endpoints
            .iter()
            .filter(|ep| {
                matches!(ep.addr.ip(), IpAddr::V4(ip) if ip.octets()[0] == 10)
                    && ep.addr.port() != 0
            })
            .count();
        instances += count;
        sites.push(Site {
            domain: format!("{name}.{SUFFIX}"),
            instances: count,
            supported: count > 0,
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
        .as_ref()
        .map(summarize)
        .ok_or_else(|| "Atlas 未返回服务目录".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use charon_core::atlas::Endpoint;

    const PRODUCTION: &str = "charon.toml";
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
        assert!(client_in(&dir).is_ok());
        assert!(!dir.exists());
        save_in(&dir, CUSTOM).unwrap();
        assert!(client_in(&dir).is_ok());
        let path = dir.join(OVERRIDE);
        #[cfg(unix)]
        {
            assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        }
        fs::write(dir.join(PRODUCTION), PROD).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("secret"));
        assert!(client_in(&dir).is_ok());
        assert!(!fs::read_to_string(&path).unwrap().contains("prod-key"));
        save_in(&dir, "https://second.example.org").unwrap();
        assert_eq!(
            custom(&dir).unwrap().unwrap().address,
            "https://second.example.org"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        save_in(&dir, DEFAULT_ATLAS_URL).unwrap();
        assert!(client_in(&dir).is_ok());
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(dir.join(PRODUCTION)).unwrap(), PROD);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ignores_legacy_credentials_at_all_addresses() {
        let dir = test_dir();
        fs::create_dir_all(&dir).unwrap();
        for file in [PRODUCTION, "desktop-default-atlas.toml"] {
            fs::write(dir.join(file), "invalid old profile").unwrap();
        }
        assert!(client_in(&dir).is_ok());
        assert_eq!(address_in(&dir).unwrap(), DEFAULT_ATLAS_URL);
        atomic_save(
            &dir,
            &dir.join(OVERRIDE),
            format!("address='{CUSTOM}'\nsecret='old'").as_bytes(),
        )
        .unwrap();
        assert!(client_in(&dir).is_ok());
        assert_eq!(address_in(&dir).unwrap(), CUSTOM);
        save_in(&dir, CUSTOM).unwrap();
        assert!(
            !fs::read_to_string(dir.join(OVERRIDE))
                .unwrap()
                .contains("secret")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn catalog_accepts_new_web_services_and_rejects_non_campus_instances() {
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
        let catalog = summarize(&Snapshot {
            etag: None,
            direct: false,
            ttl: 30,
            services: [
                ("chat".into(), vec![one, two, local]),
                ("new-api".into(), vec![Endpoint { https: true, ..one }]),
                ("off-campus".into(), vec![local]),
            ]
            .into(),
        });
        assert_eq!(catalog.instances, 3);
        assert_eq!(catalog.sites.len(), 3);
        assert_eq!(catalog.sites[0].domain, "chat.hub.xjtu.cn");
        assert_eq!(catalog.sites[0].instances, 2);
        assert!(catalog.sites[1].supported);
        assert_eq!(catalog.sites[1].domain, "new-api.hub.xjtu.cn");
        assert!(!catalog.sites[2].supported);
        assert!(!catalog.direct);
    }
}
