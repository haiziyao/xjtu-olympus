use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, validate_zone_name};

pub const SENTINEL: &str = "# Managed by XJTU-Olympus Charon";
const LAUNCH_AGENT_LABEL: &str = "cn.xjtu-launcher.charon";

fn resolver_path(zone: &str) -> Result<PathBuf, CharonError> {
    validate_zone_name(zone)?;
    Ok(PathBuf::from("/etc/resolver").join(zone))
}

fn desired_content(ip: Ipv4Addr, port: u16) -> String {
    format!("{SENTINEL}\nnameserver {ip}\nport {port}\ntimeout 2\n")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn managed_bypass_entries(zone: &str) -> Vec<String> {
    vec![
        zone.to_string(),
        format!("*.{zone}"),
        FERRY_LOOPBACK_IP.to_string(),
    ]
}

pub fn list_active_network_services() -> Vec<String> {
    let Ok(out) = Command::new("networksetup")
        .arg("-listallnetworkservices")
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .skip(1)
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('*'))
        .map(ToString::to_string)
        .collect()
}

fn get_proxy_bypass_domains(service: &str) -> Vec<String> {
    let Ok(out) = Command::new("networksetup")
        .args(["-getproxybypassdomains", service])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut domains = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("There aren't any") {
            continue;
        }
        domains.push(trimmed.to_string());
    }
    domains
}

fn build_add_bypass_commands(zone: &str) -> (Vec<String>, Vec<String>) {
    let entries = managed_bypass_entries(zone);
    let services = list_active_network_services();
    let mut cmds = Vec::new();
    let mut modified = Vec::new();

    for svc in services {
        let mut current = get_proxy_bypass_domains(&svc);
        let mut changed = false;
        for entry in &entries {
            if !current.iter().any(|d| d.eq_ignore_ascii_case(entry)) {
                current.push(entry.clone());
                changed = true;
            }
        }
        if changed {
            let args: Vec<String> = current.iter().map(|d| shell_quote(d)).collect();
            cmds.push(format!(
                "networksetup -setproxybypassdomains {} {} || true",
                shell_quote(&svc),
                args.join(" ")
            ));
        }
        modified.push(svc);
    }

    (cmds, modified)
}

fn build_remove_bypass_commands(zone: &str, saved_services: &[String]) -> Vec<String> {
    let entries = managed_bypass_entries(zone);
    let mut services = if saved_services.is_empty() {
        list_active_network_services()
    } else {
        saved_services.to_vec()
    };
    for svc in list_active_network_services() {
        if !services.contains(&svc) {
            services.push(svc);
        }
    }

    let mut cmds = Vec::new();
    for svc in services {
        let current = get_proxy_bypass_domains(&svc);
        let filtered: Vec<String> = current
            .iter()
            .filter(|d| !entries.iter().any(|e| d.eq_ignore_ascii_case(e)))
            .cloned()
            .collect();
        if filtered.len() != current.len() {
            let args = if filtered.is_empty() {
                "Empty".to_string()
            } else {
                filtered
                    .iter()
                    .map(|d| shell_quote(d))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            cmds.push(format!(
                "networksetup -setproxybypassdomains {} {} || true",
                shell_quote(&svc),
                args
            ));
        }
    }
    cmds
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

/// 仅安装 Split DNS + 代理绕过（CLI 兼容接口）
pub fn install(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<Vec<String>, CharonError> {
    let path = resolver_path(zone)?;
    let desired = desired_content(ip, port);

    if let Ok(existing) = fs::read_to_string(&path)
        && !existing.lines().next().is_some_and(|l| l.trim() == SENTINEL)
    {
        return Err(CharonError::PlatformDns(format!(
            "{} 已存在且非 Charon 托管文件，拒绝覆盖",
            path.display()
        )));
    }

    let (bypass_cmds, services) = build_add_bypass_commands(zone);
    let mut parts = vec![format!(
        "mkdir -p /etc/resolver && printf '{SENTINEL}\\nnameserver {ip}\\nport {port}\\ntimeout 2\\n' > /etc/resolver/{zone}"
    )];
    parts.extend(bypass_cmds);
    parts.push("dscacheutil -flushcache".to_string());
    let script = parts.join(" && ");

    if fs::create_dir_all("/etc/resolver").is_ok() && fs::write(&path, &desired).is_ok() {
        let _ = Command::new("/bin/sh").args(["-c", &script]).status();
        return Ok(services);
    }

    if allow_gui_prompt {
        run_macos_admin_script(&script)?;
        return Ok(services);
    }

    Err(CharonError::PlatformDns(format!(
        "写入 {} 需要管理员权限，请执行：sudo charon dns install --zone {zone} --port {port}",
        path.display()
    )))
}

/// 一键启用「校园通道」：Split DNS + macOS 系统代理绕过 + 专用回环 127.0.254.1:80 免端口转发
#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    http_target_port: u16,
    bridge_exe: &Path,
    owner_pid: u32,
    token_path: &Path,
    allow_gui_prompt: bool,
) -> Result<Vec<String>, CharonError> {
    let path = resolver_path(zone)?;
    if let Ok(existing) = fs::read_to_string(&path)
        && !existing.lines().next().is_some_and(|l| l.trim() == SENTINEL)
    {
        return Err(CharonError::PlatformDns(format!(
            "{} 已存在且非 Charon 托管文件，拒绝覆盖",
            path.display()
        )));
    }

    let (bypass_cmds, services) = build_add_bypass_commands(zone);
    let mut cmds = vec![format!(
        "mkdir -p /etc/resolver && printf '{SENTINEL}\\nnameserver {dns_ip}\\nport {dns_port}\\ntimeout 2\\n' > /etc/resolver/{zone}"
    )];
    cmds.extend(bypass_cmds);
    cmds.push(format!("ifconfig lo0 alias {FERRY_LOOPBACK_IP} up"));
    cmds.push(format!(
        "nohup {} --internal-port-bridge {FERRY_LOOPBACK_IP}:80 127.0.0.1:{http_target_port} {owner_pid} {} </dev/null >/dev/null 2>&1 &",
        shell_quote(&bridge_exe.to_string_lossy()),
        shell_quote(&token_path.to_string_lossy()),
    ));
    cmds.push("dscacheutil -flushcache".to_string());
    let script = cmds.join(" ; ");

    if is_root() {
        let status = Command::new("/bin/sh")
            .args(["-c", &script])
            .status()
            .map_err(|e| CharonError::PlatformDns(format!("执行校园通道脚本失败: {e}")))?;
        if status.success() {
            return Ok(services);
        }
        return Err(CharonError::PlatformDns("校园通道启用脚本返回非零状态".into()));
    }

    if allow_gui_prompt {
        run_macos_admin_script(&script)?;
        return Ok(services);
    }

    Err(CharonError::PlatformDns(
        "启用免端口校园通道需要管理员授权".into(),
    ))
}

/// 一键关闭并彻底清理「校园通道」（幂等：绝不影响非托管配置）
pub fn cleanup(
    zone: &str,
    saved_services: &[String],
    remove_loopback_alias: bool,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    let path = resolver_path(zone)?;
    let mut has_managed_resolver = false;
    match fs::read_to_string(&path) {
        Ok(content) => {
            if !content.lines().next().is_some_and(|l| l.trim() == SENTINEL) {
                return Err(CharonError::PlatformDns(format!(
                    "{} 非 Charon 托管文件，拒绝删除",
                    path.display()
                )));
            }
            has_managed_resolver = true;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(CharonError::PlatformDns(format!(
                "读取 {} 失败: {err}",
                path.display()
            )));
        }
    }

    let bypass_cmds = build_remove_bypass_commands(zone, saved_services);
    if !has_managed_resolver && bypass_cmds.is_empty() && !remove_loopback_alias {
        return Ok(());
    }

    let mut cmds = Vec::new();
    if has_managed_resolver {
        cmds.push(format!("rm -f /etc/resolver/{zone}"));
    }
    cmds.extend(bypass_cmds);
    if remove_loopback_alias {
        cmds.push(format!(
            "ifconfig lo0 -alias {FERRY_LOOPBACK_IP} 2>/dev/null || true"
        ));
    }
    cmds.push("dscacheutil -flushcache".to_string());
    let script = cmds.join(" ; ");

    if is_root() {
        let _ = Command::new("/bin/sh").args(["-c", &script]).status();
        return Ok(());
    }

    if allow_gui_prompt {
        run_macos_admin_script(&script)?;
        return Ok(());
    }

    Err(CharonError::PlatformDns(format!(
        "清理 {} 与代理绕过需要管理员权限，请执行：sudo charon dns cleanup --zone {zone}",
        path.display()
    )))
}

fn launch_agent_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

pub fn autostart_enabled() -> bool {
    launch_agent_path().exists()
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    let path = launch_agent_path();
    if !enabled {
        match fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(CharonError::PlatformDns(format!(
                    "移除开机自启配置失败: {err}"
                )));
            }
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CharonError::PlatformDns(format!("创建 LaunchAgents 目录失败: {e}")))?;
    }
    let exe_str = exe_path
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_str}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#
    );
    fs::write(&path, plist)
        .map_err(|e| CharonError::PlatformDns(format!("写入开机自启配置失败: {e}")))
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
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
