use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Command;

use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, validate_zone_name};

pub const SENTINEL: &str = "# Managed by XJTU-Olympus Charon";

fn resolver_path(zone: &str) -> Result<PathBuf, CharonError> {
    validate_zone_name(zone)?;
    Ok(PathBuf::from("/etc/resolver").join(zone))
}

fn desired_content(ip: Ipv4Addr, port: u16) -> String {
    format!("{SENTINEL}\nnameserver {ip}\nport {port}\ntimeout 2\n")
}

pub fn status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    let path = resolver_path(zone)?;
    match fs::read_to_string(&path) {
        Ok(content) => {
            let managed = content.lines().next().is_some_and(|l| l.trim() == SENTINEL);
            Ok(SplitDnsStatus {
                backend: "macos-resolver".to_string(),
                zone: zone.to_string(),
                installed: true,
                managed_by_charon: managed,
                detail: path.display().to_string(),
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(SplitDnsStatus {
            backend: "macos-resolver".to_string(),
            zone: zone.to_string(),
            installed: false,
            managed_by_charon: false,
            detail: path.display().to_string(),
        }),
        Err(err) => Err(CharonError::PlatformDns(format!(
            "读取 {} 失败: {err}",
            path.display()
        ))),
    }
}

pub fn install(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    let path = resolver_path(zone)?;
    let desired = desired_content(ip, port);

    if let Ok(existing) = fs::read_to_string(&path) {
        if existing == desired {
            flush_dns_cache();
            return Ok(());
        }
        if !existing.lines().next().is_some_and(|l| l.trim() == SENTINEL) {
            return Err(CharonError::PlatformDns(format!(
                "{} 已存在且非 Charon 托管文件，拒绝覆盖",
                path.display()
            )));
        }
    }

    // 1. 若当前进程已有 root 权限，直接原子写入
    if fs::create_dir_all("/etc/resolver").is_ok() && fs::write(&path, &desired).is_ok() {
        flush_dns_cache();
        return Ok(());
    }

    // 2. GUI 模式下使用 macOS 原生管理员授权弹窗（zone/ip/port 均已严格白名单校验）
    if allow_gui_prompt {
        let script = format!(
            "mkdir -p /etc/resolver && printf '{SENTINEL}\\nnameserver {ip}\\nport {port}\\ntimeout 2\\n' > /etc/resolver/{zone} && dscacheutil -flushcache"
        );
        run_macos_admin_script(&script)?;
        return Ok(());
    }

    Err(CharonError::PlatformDns(format!(
        "写入 {} 需要管理员权限，请执行：sudo charon dns install --zone {zone} --port {port}",
        path.display()
    )))
}

pub fn cleanup(zone: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    let path = resolver_path(zone)?;
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(CharonError::PlatformDns(format!(
                "读取 {} 失败: {err}",
                path.display()
            )));
        }
    };

    if !content.lines().next().is_some_and(|l| l.trim() == SENTINEL) {
        return Err(CharonError::PlatformDns(format!(
            "{} 非 Charon 托管文件，拒绝删除",
            path.display()
        )));
    }

    if fs::remove_file(&path).is_ok() {
        flush_dns_cache();
        return Ok(());
    }

    if allow_gui_prompt {
        let script = format!("rm -f /etc/resolver/{zone} && dscacheutil -flushcache");
        run_macos_admin_script(&script)?;
        return Ok(());
    }

    Err(CharonError::PlatformDns(format!(
        "删除 {} 需要管理员权限，请执行：sudo charon dns cleanup --zone {zone}",
        path.display()
    )))
}

fn flush_dns_cache() {
    let _ = Command::new("dscacheutil").arg("-flushcache").status();
}

fn run_macos_admin_script(shell_cmd: &str) -> Result<(), CharonError> {
    let apple_script = format!(
        "do shell script \"{}\" with administrator privileges",
        shell_cmd.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let output = Command::new("osascript")
        .arg("-e")
        .arg(&apple_script)
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("调用 osascript 失败: {e}")))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(CharonError::PlatformDns(format!(
            "管理员授权未完成或执行失败: {}",
            stderr.trim()
        )))
    }
}
