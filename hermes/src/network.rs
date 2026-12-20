use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Context, Result, bail};

const IGNORED_IFACE_PREFIXES: &[&str] = &[
    "lo",
    "docker",
    "br-",
    "veth",
    "virbr",
    "utun",
    "wg",
    "tailscale",
    "bridge",
    "awdl",
    "llw",
    "anpi",
    "gif",
    "stf",
];

/// 自动探测本机校园网 IPv4（优先使用指定网卡，否则过滤虚拟网卡后优先选 10.0.0.0/8）
pub fn detect_campus_ip(preferred_interface: Option<&str>) -> Result<IpAddr> {
    let ifaces = if_addrs::get_if_addrs().context("枚举本机网卡地址失败")?;
    let candidates: Vec<(String, IpAddr)> = ifaces
        .into_iter()
        .filter(|iface| !iface.is_loopback())
        .map(|iface| {
            let ip = iface.ip();
            (iface.name, ip)
        })
        .collect();

    select_campus_ip(&candidates, preferred_interface)
}

fn is_ignored_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IGNORED_IFACE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn select_campus_ip(
    candidates: &[(String, IpAddr)],
    preferred_interface: Option<&str>,
) -> Result<IpAddr> {
    if let Some(target) = preferred_interface
        && !target.trim().is_empty()
    {
        if let Some((_, ip)) = candidates.iter().find(|(name, ip)| {
            name == target
                && matches!(ip, IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local())
        }) {
            return Ok(*ip);
        }
        bail!("campus_interface 指定的网卡未找到可用的非回环 IPv4 地址");
    }

    let valid_v4: Vec<(&str, Ipv4Addr)> = candidates
        .iter()
        .filter_map(|(name, ip)| match ip {
            IpAddr::V4(v4)
                if !v4.is_loopback() && !v4.is_link_local() && !is_ignored_interface(name) =>
            {
                Some((name.as_str(), *v4))
            }
            _ => None,
        })
        .collect();

    // 1. 优先选 10.0.0.0/8（校园网常用私网段）
    if let Some((_, v4)) = valid_v4.iter().find(|(_, v4)| v4.octets()[0] == 10) {
        return Ok(IpAddr::V4(*v4));
    }
    // 2. 其次选其他 RFC1918 私网 IPv4（如 172.16/12、192.168/16）
    if let Some((_, v4)) = valid_v4.iter().find(|(_, v4)| v4.is_private()) {
        return Ok(IpAddr::V4(*v4));
    }
    // 3. 兜底取任意可用非虚拟 IPv4
    if let Some((_, v4)) = valid_v4.first() {
        return Ok(IpAddr::V4(*v4));
    }

    bail!("未能探测到可用的本机 IPv4 地址")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_explicit_interface() {
        let candidates = vec![
            ("eth0".into(), "192.168.1.20".parse().unwrap()),
            ("wlan0".into(), "10.69.254.9".parse().unwrap()),
        ];
        let ip = select_campus_ip(&candidates, Some("eth0")).unwrap();
        assert_eq!(ip, "192.168.1.20".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn skips_docker_and_prefers_campus_10_net() {
        let candidates = vec![
            ("docker0".into(), "172.17.0.1".parse().unwrap()),
            ("veth1234".into(), "10.0.0.2".parse().unwrap()),
            ("en0".into(), "192.168.31.10".parse().unwrap()),
            ("wlan0".into(), "10.69.254.9".parse().unwrap()),
        ];
        let ip = select_campus_ip(&candidates, None).unwrap();
        assert_eq!(ip, "10.69.254.9".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn falls_back_to_private_ipv4_when_no_10_net() {
        let candidates = vec![
            ("utun3".into(), "10.99.0.1".parse().unwrap()),
            ("en0".into(), "192.168.1.88".parse().unwrap()),
        ];
        let ip = select_campus_ip(&candidates, None).unwrap();
        assert_eq!(ip, "192.168.1.88".parse::<IpAddr>().unwrap());
    }
}
