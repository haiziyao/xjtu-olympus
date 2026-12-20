use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    net::Ipv4Addr,
};

/// 一个私有域下可通过本地入口访问的 Web 服务集合。
#[derive(Debug, Clone)]
pub struct WebZone {
    suffix: String,
    address: Ipv4Addr,
    services: BTreeSet<String>,
}

/// 多个私有域的不可变快照。允许父子域并存。
#[derive(Debug, Clone)]
pub struct WebZones {
    zones: BTreeMap<String, WebZone>,
}

impl WebZones {
    /// 创建域集合。空集合不接管任何名称。
    ///
    /// # Errors
    /// 规范化后域名重复时返回 [`ZoneError::DuplicateZone`]。
    pub fn new(zones: impl IntoIterator<Item = WebZone>) -> Result<Self, ZoneError> {
        let mut index = BTreeMap::new();
        for zone in zones {
            if index.insert(zone.suffix.clone(), zone).is_some() {
                return Err(ZoneError::DuplicateZone);
            }
        }
        Ok(Self { zones: index })
    }

    /// 从完整名称开始逐个去掉最左侧标签，优先匹配最具体的域。
    pub fn zone_for(&self, host: &str) -> Option<&WebZone> {
        let host = host_name(host);
        if host.len() > 253 {
            return None;
        }
        let normalized = host.to_ascii_lowercase();
        let mut suffix = normalized.as_str();
        loop {
            if let Some(zone) = self.zones.get(suffix) {
                return Some(zone);
            }
            suffix = suffix.split_once('.')?.1;
        }
    }

    /// 选定域后只查询该域，避免未注册的服务误投父域。
    pub fn lookup(&self, host: &str) -> Lookup<'_> {
        match self.zone_for(host) {
            Some(zone) => zone.lookup(host),
            None => Lookup::OutsideZone,
        }
    }
}

/// 区分域外名称与私有域内不存在的服务，供 DNS 和 HTTP 调用方分别处理。
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup<'a> {
    /// 当前域不负责此名称。
    OutsideZone,
    /// 名称在域内，但没有匹配的服务。根域本身也没有默认服务。
    UnknownService,
    /// 对应服务的规范名称和本地入口地址。
    Web { service: &'a str, address: Ipv4Addr },
}

/// 构造私有域失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneError {
    DuplicateZone,
    InvalidZone,
    InvalidService,
    NameTooLong,
    NotLoopback,
}

impl fmt::Display for ZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DuplicateZone => "私有域名重复",
            Self::InvalidZone => "私有域名需要至少两个有效的 ASCII 标签",
            Self::InvalidService => "服务名必须是单个有效的 ASCII 主机名标签",
            Self::NameTooLong => "完整服务域名超过 253 字节",
            Self::NotLoopback => "Web 入口必须使用 IPv4 回环地址",
        })
    }
}

impl Error for ZoneError {}

fn valid_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn host_name(name: &str) -> &str {
    name.strip_suffix('.').unwrap_or(name)
}

impl WebZone {
    /// 小写且不带末尾根标签点的域名后缀。
    pub fn suffix(&self) -> &str {
        &self.suffix
    }

    /// 创建完整快照。同名实例合并为一个服务，大小写不敏感。
    ///
    /// # Errors
    /// 地址非回环、域名或任一服务名无效时拒绝整份快照。
    pub fn new(
        zone: &str,
        address: Ipv4Addr,
        services: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, ZoneError> {
        if !address.is_loopback() {
            return Err(ZoneError::NotLoopback);
        }
        let zone = host_name(zone);
        if !zone.contains('.') || !zone.split('.').all(valid_label) {
            return Err(ZoneError::InvalidZone);
        }
        // 至少留一个点和一个字符给服务名，空快照也必须能容纳服务。
        if zone.len() > 251 {
            return Err(ZoneError::NameTooLong);
        }
        let mut names = BTreeSet::new();
        for service in services {
            let label = service.as_ref();
            if !valid_label(label) {
                return Err(ZoneError::InvalidService);
            }
            if label.len() + 1 + zone.len() > 253 {
                return Err(ZoneError::NameTooLong);
            }
            names.insert(label.to_ascii_lowercase());
        }
        Ok(Self {
            suffix: zone.to_ascii_lowercase(),
            address,
            services: names,
        })
    }

    /// 匹配纯主机名，允许一个末尾的 DNS 根标签点。只接受直接子域。
    pub fn lookup(&self, host: &str) -> Lookup<'_> {
        let host = host_name(host);
        if host.eq_ignore_ascii_case(&self.suffix) {
            return Lookup::UnknownService;
        }
        let Some((label, suffix)) =
            host.split_at_checked(host.len().saturating_sub(self.suffix.len()))
        else {
            return Lookup::OutsideZone;
        };
        let Some(label) = label.strip_suffix('.') else {
            return Lookup::OutsideZone;
        };
        if !suffix.eq_ignore_ascii_case(&self.suffix) {
            return Lookup::OutsideZone;
        }
        if !valid_label(label) {
            return Lookup::UnknownService;
        }
        match self.services.get(&label.to_ascii_lowercase()) {
            Some(service) => Lookup::Web {
                service,
                address: self.address,
            },
            None => Lookup::UnknownService,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_configuration_as_a_unit() {
        for zone in [
            "",
            ".",
            "test",
            ".lab.test",
            "lab..test",
            "-bad.test",
            "lab.test..",
            "*.test",
        ] {
            assert_eq!(
                WebZone::new(zone, Ipv4Addr::LOCALHOST, ["web"]).unwrap_err(),
                ZoneError::InvalidZone
            );
        }
        for name in [
            "",
            "a.b",
            "bad-",
            "a_b",
            "web:80",
            " web",
            "中文",
            &"a".repeat(64),
        ] {
            assert_eq!(
                WebZone::new("lab.test", Ipv4Addr::LOCALHOST, ["web", name]).unwrap_err(),
                ZoneError::InvalidService
            );
        }
        for ip in [Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(192, 0, 2, 1)] {
            assert_eq!(
                WebZone::new("lab.test", ip, ["web"]).unwrap_err(),
                ZoneError::NotLoopback
            );
        }
    }

    #[test]
    fn checks_combined_length_without_counting_the_root_dot() {
        let label = "a".repeat(63);
        let suffix = format!("{label}.{label}.{}.", "b".repeat(61));
        let zone = WebZone::new(&suffix, Ipv4Addr::LOCALHOST, [&label]).unwrap();
        assert!(matches!(
            zone.lookup(&format!("{label}.{suffix}")),
            Lookup::Web { .. }
        ));
        let longer = format!("b{suffix}");
        assert_eq!(
            WebZone::new(&longer, Ipv4Addr::LOCALHOST, [&label]).unwrap_err(),
            ZoneError::InvalidZone
        );
        let longer = format!("{label}.{label}.{}", "b".repeat(62));
        assert_eq!(
            WebZone::new(&longer, Ipv4Addr::LOCALHOST, [&label]).unwrap_err(),
            ZoneError::NameTooLong
        );
    }
}
