use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, state, validate_zone_name};
use crate::tls::LOCAL_CA_COMMON_NAME;

pub const SENTINEL: &str = "# Managed by XJTU-Olympus Charon";
const LAUNCH_AGENT_LABEL: &str = "cn.xjtu-launcher.charon";
const BRIDGE_LAUNCHD_LABEL: &str = "cn.xjtu-launcher.charon-bridge";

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

/// 自动探测 `127.0.254.1` ~ `127.0.254.254` 中 80 与 443 端口均未被占用的专属回环 IP
pub fn pick_available_ferry_ip() -> Ipv4Addr {
    for last in 1..=254u8 {
        let candidate = Ipv4Addr::new(127, 0, 254, last);
        let addr80 = SocketAddr::from((candidate, 80));
        let addr443 = SocketAddr::from((candidate, 443));
        if TcpStream::connect_timeout(&addr80, Duration::from_millis(30)).is_err()
            && TcpStream::connect_timeout(&addr443, Duration::from_millis(30)).is_err()
        {
            return candidate;
        }
    }
    FERRY_LOOPBACK_IP
}

pub fn managed_bypass_entries(zone: &str, ferry_ip: Option<Ipv4Addr>) -> Vec<String> {
    let mut list = vec![zone.to_string(), format!("*.{zone}")];
    if let Some(ip) = ferry_ip {
        list.push(ip.to_string());
    }
    let default_ip = FERRY_LOOPBACK_IP.to_string();
    if !list.contains(&default_ip) {
        list.push(default_ip);
    }
    list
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

/// 尝试直接通过当前进程调用 `networksetup` 更新绕过列表，返回未能直接更新而需放入提权脚本的命令
fn apply_add_bypass_directly_or_defer(zone: &str, ferry_ip: Ipv4Addr) -> (Vec<String>, Vec<String>) {
    let entries = vec![zone.to_string(), format!("*.{zone}"), ferry_ip.to_string()];
    let services = list_active_network_services();
    let mut deferred_cmds = Vec::new();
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
            let ok = Command::new("networksetup")
                .arg("-setproxybypassdomains")
                .arg(&svc)
                .args(&current)
                .output()
                .is_ok_and(|o| o.status.success());
            if ok {
                state::append_log("INFO", &format!("已更新网卡 '{svc}' 系统代理绕过列表"));
            } else {
                let args: Vec<String> = current.iter().map(|d| shell_quote(d)).collect();
                deferred_cmds.push(format!(
                    "networksetup -setproxybypassdomains {} {} || true",
                    shell_quote(&svc),
                    args.join(" ")
                ));
            }
        }
        modified.push(svc);
    }

    (deferred_cmds, modified)
}

/// 解析 `scutil --proxy` 输出：仅当系统代理处于开启状态，且 `ExceptionsList` 缺少任一目标绕过项时返回 `true`
fn parse_scutil_proxy_missing_bypass(scutil_output: &str, required: &[String]) -> bool {
    let mut proxy_enabled = false;
    let mut in_exceptions = false;
    let mut existing = Vec::new();

    for raw in scutil_output.lines() {
        let line = raw.trim();
        if line.starts_with("HTTPEnable :")
            || line.starts_with("HTTPSEnable :")
            || line.starts_with("SOCKSEnable :")
        {
            if line.split(':').nth(1).is_some_and(|v| v.trim() == "1") {
                proxy_enabled = true;
            }
            continue;
        }
        if line.starts_with("ExceptionsList :") {
            in_exceptions = true;
            continue;
        }
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, val)) = line.split_once(':') {
                let item = val.trim();
                if !item.is_empty() {
                    existing.push(item.to_string());
                }
            }
        }
    }

    if !proxy_enabled {
        return false;
    }

    required
        .iter()
        .any(|req| !existing.iter().any(|cur| cur.eq_ignore_ascii_case(req)))
}

/// 检查当前 macOS 系统代理是否丢失了 Charon 绕过项（例如 `ifconfig lo0 alias`、切 Wi-Fi 或开关 Clash 时被代理软件重置），
/// 若丢失则直接通过非特权 `networksetup` 静默补回。返回是否执行了补写。
pub fn ensure_proxy_bypass_if_missing(zone: &str, ferry_ip: Ipv4Addr) -> bool {
    let required = vec![zone.to_string(), format!("*.{zone}"), ferry_ip.to_string()];
    let Ok(out) = Command::new("scutil").arg("--proxy").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if !parse_scutil_proxy_missing_bypass(&text, &required) {
        return false;
    }

    let mut updated_any = false;
    for svc in list_active_network_services() {
        let mut current = get_proxy_bypass_domains(&svc);
        let mut changed = false;
        for entry in &required {
            if !current.iter().any(|d| d.eq_ignore_ascii_case(entry)) {
                current.push(entry.clone());
                changed = true;
            }
        }
        if changed
            && Command::new("networksetup")
                .arg("-setproxybypassdomains")
                .arg(&svc)
                .args(&current)
                .output()
                .is_ok_and(|o| o.status.success())
        {
            state::append_log(
                "INFO",
                &format!("检测到系统代理绕过被外部代理软件重置，已自动补回网卡 '{svc}'"),
            );
            updated_any = true;
        }
    }
    updated_any
}

fn apply_remove_bypass_directly_or_defer(
    zone: &str,
    saved_services: &[String],
    ferry_ip: Option<Ipv4Addr>,
) -> Vec<String> {
    let entries = managed_bypass_entries(zone, ferry_ip);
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

    let mut deferred_cmds = Vec::new();
    for svc in services {
        let current = get_proxy_bypass_domains(&svc);
        let filtered: Vec<String> = current
            .iter()
            .filter(|d| !entries.iter().any(|e| d.eq_ignore_ascii_case(e)))
            .cloned()
            .collect();
        if filtered.len() != current.len() {
            let mut cmd = Command::new("networksetup");
            cmd.arg("-setproxybypassdomains").arg(&svc);
            if filtered.is_empty() {
                cmd.arg("Empty");
            } else {
                cmd.args(&filtered);
            }
            let ok = cmd.output().is_ok_and(|o| o.status.success());
            if !ok {
                let args = if filtered.is_empty() {
                    "Empty".to_string()
                } else {
                    filtered
                        .iter()
                        .map(|d| shell_quote(d))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                deferred_cmds.push(format!(
                    "networksetup -setproxybypassdomains {} {} || true",
                    shell_quote(&svc),
                    args
                ));
            }
        }
    }
    deferred_cmds
}

#[allow(clippy::too_many_arguments)]
fn build_enable_shell_script(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
    https_target_port: Option<u16>,
    ca_cert_path: Option<&Path>,
    bridge_exe: &Path,
    owner_pid: u32,
    token_path: &Path,
    bypass_cmds: &[String],
) -> String {
    let mut lines = vec![format!(
        "mkdir -p /etc/resolver && printf '{SENTINEL}\\nnameserver {dns_ip}\\nport {dns_port}\\ntimeout 2\\n' > /etc/resolver/{zone}"
    )];
    if let Some(ca_path) = ca_cert_path {
        let cn = shell_quote(LOCAL_CA_COMMON_NAME);
        let ca = shell_quote(&ca_path.to_string_lossy());
        lines.push(format!(
            "security delete-certificate -c {cn} /Library/Keychains/System.keychain 2>/dev/null || true"
        ));
        lines.push(format!(
            "security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain {ca}"
        ));
    }
    lines.push(format!("ifconfig lo0 alias {ferry_ip} up"));
    // 通过 launchctl submit 提交为非持久化内存任务，避免 osascript 退出时回收后台子进程；重启自动消失
    lines.push(format!(
        "launchctl remove {BRIDGE_LAUNCHD_LABEL} 2>/dev/null || true"
    ));
    let mut bridge_cmd = format!(
        "launchctl submit -l {BRIDGE_LAUNCHD_LABEL} -- {} --internal-port-bridge {ferry_ip}:80 127.0.0.1:{http_target_port} {owner_pid} {}",
        shell_quote(&bridge_exe.to_string_lossy()),
        shell_quote(&token_path.to_string_lossy()),
    );
    if let Some(hp) = https_target_port {
        bridge_cmd.push_str(&format!(" --tcp {ferry_ip}:443 127.0.0.1:{hp}"));
    }
    lines.push(bridge_cmd);
    lines.extend(bypass_cmds.iter().cloned());
    lines.push("dscacheutil -flushcache".to_string());
    lines.join("\n")
}

fn build_cleanup_shell_script(
    zone: &str,
    has_managed_resolver: bool,
    bypass_cmds: &[String],
    remove_alias_ip: Option<Ipv4Addr>,
) -> String {
    let mut lines = Vec::new();
    if has_managed_resolver {
        lines.push(format!("rm -f /etc/resolver/{zone}"));
    }
    let cn = shell_quote(LOCAL_CA_COMMON_NAME);
    lines.push(format!(
        "security delete-certificate -c {cn} /Library/Keychains/System.keychain 2>/dev/null || true"
    ));
    lines.extend(bypass_cmds.iter().cloned());
    if let Some(ip) = remove_alias_ip {
        lines.push(format!(
            "launchctl remove {BRIDGE_LAUNCHD_LABEL} 2>/dev/null || true"
        ));
        lines.push(format!("ifconfig lo0 -alias {ip} 2>/dev/null || true"));
    }
    lines.push("dscacheutil -flushcache".to_string());
    lines.join("\n")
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

    let (bypass_cmds, services) = apply_add_bypass_directly_or_defer(zone, FERRY_LOOPBACK_IP);
    let mut lines = vec![format!(
        "mkdir -p /etc/resolver && printf '{SENTINEL}\\nnameserver {ip}\\nport {port}\\ntimeout 2\\n' > /etc/resolver/{zone}"
    )];
    lines.extend(bypass_cmds);
    lines.push("dscacheutil -flushcache".to_string());
    let script = lines.join("\n");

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

/// 一键启用「校园通道」：Split DNS + 系统代理绕过 + 本地 Root CA 信任 + 专用回环 `<ferry_ip>:80/443` 免端口转发
#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
    https_target_port: Option<u16>,
    ca_cert_path: Option<&Path>,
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

    let (bypass_cmds, services) = apply_add_bypass_directly_or_defer(zone, ferry_ip);
    let script = build_enable_shell_script(
        zone,
        dns_ip,
        dns_port,
        ferry_ip,
        http_target_port,
        https_target_port,
        ca_cert_path,
        bridge_exe,
        owner_pid,
        token_path,
        &bypass_cmds,
    );
    state::append_log(
        "INFO",
        &format!(
            "准备开启校园通道: zone={zone}, dns={dns_ip}:{dns_port}, ferry={ferry_ip}:80 -> 127.0.0.1:{http_target_port}, https={https_target_port:?}"
        ),
    );

    if is_root() {
        let status = Command::new("/bin/sh")
            .args(["-c", &script])
            .status()
            .map_err(|e| CharonError::PlatformDns(format!("执行校园通道脚本失败: {e}")))?;
        if status.success() {
            return Ok(services);
        }
        return Err(CharonError::PlatformDns(
            "校园通道启用脚本返回非零状态".into(),
        ));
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
    saved_ferry_ip: Option<Ipv4Addr>,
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

    let bypass_cmds = apply_remove_bypass_directly_or_defer(zone, saved_services, saved_ferry_ip);
    let alias_ip = remove_loopback_alias.then_some(saved_ferry_ip.unwrap_or(FERRY_LOOPBACK_IP));
    if !has_managed_resolver && bypass_cmds.is_empty() && alias_ip.is_none() {
        return Ok(());
    }

    let script = build_cleanup_shell_script(zone, has_managed_resolver, &bypass_cmds, alias_ip);
    state::append_log("INFO", &format!("准备清理校园通道: zone={zone}"));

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
    let escaped = shell_cmd
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    let apple_script = format!("do shell script \"{escaped}\" with administrator privileges");
    let output = Command::new("osascript")
        .arg("-e")
        .arg(&apple_script)
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("调用 osascript 失败: {e}")))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        state::append_log("ERROR", &format!("macOS 管理员脚本执行失败:\n{stderr}"));
        if stderr.contains("User canceled") || stderr.contains("(-128)") {
            return Err(CharonError::PlatformDns("已取消管理员授权".into()));
        }
        Err(CharonError::PlatformDns(
            "系统网络配置失败，请点击下方「查看日志」排查".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_and_cleanup_scripts_pass_posix_sh_syntax_check() {
        let bypass = vec![
            "networksetup -setproxybypassdomains 'Wi-Fi' '127.0.0.1' 'hub.xjtu.cn' '*.hub.xjtu.cn' '127.0.254.1' || true"
                .to_string(),
        ];
        let enable_script = build_enable_shell_script(
            "hub.xjtu.cn",
            Ipv4Addr::LOCALHOST,
            15353,
            Ipv4Addr::new(127, 0, 254, 1),
            54321,
            Some(54322),
            Some(Path::new("/tmp/charon-root-ca.crt")),
            Path::new("/tmp/charon-gui"),
            99999,
            Path::new("/tmp/charon-bridge.alive"),
            &bypass,
        );
        let check_enable = Command::new("/bin/sh")
            .args(["-n", "-c", &enable_script])
            .output()
            .unwrap();
        assert!(
            check_enable.status.success(),
            "enable script syntax error: {}",
            String::from_utf8_lossy(&check_enable.stderr)
        );

        let cleanup_script = build_cleanup_shell_script(
            "hub.xjtu.cn",
            true,
            &bypass,
            Some(Ipv4Addr::new(127, 0, 254, 1)),
        );
        let check_cleanup = Command::new("/bin/sh")
            .args(["-n", "-c", &cleanup_script])
            .output()
            .unwrap();
        assert!(
            check_cleanup.status.success(),
            "cleanup script syntax error: {}",
            String::from_utf8_lossy(&check_cleanup.stderr)
        );
    }

    #[test]
    fn scutil_proxy_bypass_detection_works() {
        let req = vec![
            "hub.xjtu.cn".to_string(),
            "*.hub.xjtu.cn".to_string(),
            "127.0.254.1".to_string(),
        ];

        let clash_missing = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
    2 : *.local
  }
  HTTPEnable : 1
  HTTPPort : 7890
}"#;
        assert!(parse_scutil_proxy_missing_bypass(clash_missing, &req));

        let clash_complete = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : hub.xjtu.cn
    2 : *.hub.xjtu.cn
    3 : 127.0.254.1
  }
  HTTPEnable : 1
}"#;
        assert!(!parse_scutil_proxy_missing_bypass(clash_complete, &req));

        let clash_partial = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : *.hub.xjtu.cn
    2 : 127.0.254.1
  }
  SOCKSEnable : 1
}"#;
        assert!(parse_scutil_proxy_missing_bypass(clash_partial, &req));

        let proxy_off = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
  }
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 0
}"#;
        assert!(!parse_scutil_proxy_missing_bypass(proxy_off, &req));
    }
}
