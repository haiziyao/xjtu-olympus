#[cfg(target_os = "macos")]
mod macos;
pub mod state;

use std::net::Ipv4Addr;

use crate::error::CharonError;
use crate::platform::state::{ConfigPhase, DnsPlatformState};

#[derive(Debug, Clone)]
pub struct SplitDnsStatus {
    pub backend: String,
    pub zone: String,
    pub installed: bool,
    pub managed_by_charon: bool,
    pub detail: String,
}

/// 严格校验私有域名后缀格式（仅允许小写字母、数字、点、短横线，且禁止路径穿越）
pub fn validate_zone_name(zone: &str) -> Result<(), CharonError> {
    if zone.is_empty()
        || zone.len() > 253
        || zone.starts_with('.')
        || zone.ends_with('.')
        || zone.contains("..")
        || !zone.contains('.')
        || !zone
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return Err(CharonError::PlatformDns(format!(
            "非法的私有 DNS 命名空间: {zone}"
        )));
    }
    Ok(())
}

pub fn split_dns_status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    validate_zone_name(zone)?;
    #[cfg(target_os = "macos")]
    {
        macos::status(zone)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(SplitDnsStatus {
            backend: "unsupported".to_string(),
            zone: zone.to_string(),
            installed: false,
            managed_by_charon: false,
            detail: "当前平台暂未实现自动 Split DNS，请先手动测试本地 UDP DNS".to_string(),
        })
    }
}

/// 幂等安装局部 Split DNS 规则并写入事务状态文件
pub fn install_split_dns(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;

    let mut st = DnsPlatformState {
        schema_version: 1,
        owner_pid: std::process::id(),
        backend: current_backend_name().to_string(),
        zone: zone.to_string(),
        listen_ip: ip.to_string(),
        listen_port: port,
        phase: ConfigPhase::Applying,
    };
    let _ = state::save_state(&st);

    let res = {
        #[cfg(target_os = "macos")]
        {
            macos::install(zone, ip, port, allow_gui_prompt)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (ip, port, allow_gui_prompt);
            Err(CharonError::PlatformDns(
                "当前操作系统暂未实现自动 Split DNS 安装（Phase 4 计划支持 Windows NRPT 与 Linux systemd-resolved）".into(),
            ))
        }
    };

    match res {
        Ok(()) => {
            st.phase = ConfigPhase::Active;
            let _ = state::save_state(&st);
            Ok(())
        }
        Err(err) => {
            state::remove_state();
            Err(err)
        }
    }
}

/// 幂等清理 Charon 托管的局部 Split DNS 规则
pub fn cleanup_split_dns(zone: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    validate_zone_name(zone)?;

    if let Some(mut st) = state::load_state() {
        st.phase = ConfigPhase::Cleaning;
        let _ = state::save_state(&st);
    }

    let res = {
        #[cfg(target_os = "macos")]
        {
            macos::cleanup(zone, allow_gui_prompt)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = allow_gui_prompt;
            Ok(())
        }
    };

    if res.is_ok() {
        state::remove_state();
    }
    res
}

fn current_backend_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos-resolver"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "unsupported"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_zone_names_strictly() {
        assert!(validate_zone_name("hub.xjtu.cn").is_ok());
        assert!(validate_zone_name("hub.olympus.test").is_ok());
        assert!(validate_zone_name("../etc/passwd").is_err());
        assert!(validate_zone_name("hub;rm -rf /").is_err());
        assert!(validate_zone_name("localhost").is_err());
    }
}
