//! 相同用户名和设备名始终派生相同的 fpVisitorId。不得加入包版本、进程、路径或随机盐。
use crate::ContextError;
use sha2::{Digest, Sha256};

/// 固定的跨应用格式。用户名保留大小写和前导零，设备名忽略 ASCII 大小写。
/// 只用于关联客户端，不能作为身份或设备所有权证明。
pub fn derive_visitor_id(username: &str, device_name: &str) -> Result<String, ContextError> {
    let username = username.trim();
    let device_name = device_name.trim().to_ascii_lowercase();
    if username.is_empty() || device_name.is_empty() || device_name.chars().any(char::is_control) {
        return Err(ContextError::InvalidDeviceInput);
    }
    let mut hash = Sha256::new();
    hash.update(b"xjtu-login-core/fpVisitorId\0");
    for field in [username, device_name.as_str()] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    Ok(hex::encode(&hash.finalize()[..8]))
}

// 不读硬件序列号、MAC 地址或个人目录。读取失败时交给调用方指定，不改变算法。
#[cfg(target_os = "macos")]
pub(crate) fn local_name() -> Result<String, ContextError> {
    let output = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "LocalHostName"])
        .output()
        .map_err(|_| ContextError::DeviceNameUnavailable)?;
    if !output.status.success() {
        return Err(ContextError::DeviceNameUnavailable);
    }
    String::from_utf8(output.stdout).map_err(|_| ContextError::DeviceNameUnavailable)
}

#[cfg(target_os = "linux")]
pub(crate) fn local_name() -> Result<String, ContextError> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map_err(|_| ContextError::DeviceNameUnavailable)
}

#[cfg(windows)]
pub(crate) fn local_name() -> Result<String, ContextError> {
    std::env::var("COMPUTERNAME").map_err(|_| ContextError::DeviceNameUnavailable)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn local_name() -> Result<String, ContextError> {
    Err(ContextError::DeviceNameUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_cross_application_format() {
        let id = derive_visitor_id(" 00123 ", "Laptop-A\n").unwrap();
        assert_eq!(id, "30780639f04907e9");
        assert_eq!(id, derive_visitor_id("00123", "laptop-a").unwrap());
        assert_ne!(id, derive_visitor_id("123", "laptop-a").unwrap());
        assert_ne!(id, derive_visitor_id("00123", "laptop-b").unwrap());
        assert_ne!(
            derive_visitor_id("ab", "c").unwrap(),
            derive_visitor_id("a", "bc").unwrap()
        );
        assert!(derive_visitor_id("00123", " ").is_err());
    }
}
