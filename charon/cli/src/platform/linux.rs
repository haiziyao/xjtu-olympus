use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, state, validate_zone_name};

const DUMMY_IFACE: &str = "charon0";
const DUMMY_LINK_IP: &str = "169.254.254.1/32";
const DESKTOP_FILE: &str = "cn.xjtu-launcher.charon.desktop";

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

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

fn format_dns_target(ip: Ipv4Addr, port: u16) -> String {
    if port == 53 {
        ip.to_string()
    } else {
        format!("{ip}:{port}")
    }
}

fn build_install_dns_script(zone: &str, dns_ip: Ipv4Addr, dns_port: u16) -> String {
    let target = format_dns_target(dns_ip, dns_port);
    [
        format!("ip link show {DUMMY_IFACE} >/dev/null 2>&1 || ip link add {DUMMY_IFACE} type dummy"),
        format!("ip addr replace {DUMMY_LINK_IP} dev {DUMMY_IFACE}"),
        format!("ip link set {DUMMY_IFACE} up"),
        format!("resolvectl dns {DUMMY_IFACE} {target}"),
        format!("resolvectl domain {DUMMY_IFACE} '~{zone}'"),
        format!("resolvectl default-route {DUMMY_IFACE} false"),
    ]
    .join("\n")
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
) -> String {
    let mut lines = vec![build_install_dns_script(zone, dns_ip, dns_port)];
    if let Some(ca_path) = ca_cert_path {
        let ca = shell_quote(&ca_path.to_string_lossy());
        lines.push(format!(
            "if [ -d /usr/local/share/ca-certificates ] && command -v update-ca-certificates >/dev/null 2>&1; then cp {ca} /usr/local/share/ca-certificates/charon-local-root-ca.crt && update-ca-certificates >/dev/null 2>&1 || true; elif [ -d /etc/pki/ca-trust/source/anchors ] && command -v update-ca-trust >/dev/null 2>&1; then cp {ca} /etc/pki/ca-trust/source/anchors/charon-local-root-ca.crt && update-ca-trust extract >/dev/null 2>&1 || true; elif [ -d /etc/ca-certificates/trust-source/anchors ] && command -v trust >/dev/null 2>&1; then cp {ca} /etc/ca-certificates/trust-source/anchors/charon-local-root-ca.crt && trust extract-compat >/dev/null 2>&1 || true; fi"
        ));
    }
    let https_arg = https_target_port
        .map(|hp| format!(" --tcp {ferry_ip}:443 127.0.0.1:{hp}"))
        .unwrap_or_default();
    lines.push(format!(
        "nohup {} --internal-port-bridge {ferry_ip}:80 127.0.0.1:{http_target_port} {owner_pid} {}{https_arg} </dev/null >/dev/null 2>&1 &",
        shell_quote(&bridge_exe.to_string_lossy()),
        shell_quote(&token_path.to_string_lossy()),
    ));
    lines.join("\n")
}

fn build_cleanup_shell_script() -> String {
    [
        format!("resolvectl revert {DUMMY_IFACE} 2>/dev/null || true"),
        format!("ip link del {DUMMY_IFACE} 2>/dev/null || true"),
        "if [ -f /usr/local/share/ca-certificates/charon-local-root-ca.crt ]; then rm -f /usr/local/share/ca-certificates/charon-local-root-ca.crt && update-ca-certificates --fresh >/dev/null 2>&1 || true; fi".to_string(),
        "if [ -f /etc/pki/ca-trust/source/anchors/charon-local-root-ca.crt ]; then rm -f /etc/pki/ca-trust/source/anchors/charon-local-root-ca.crt && update-ca-trust extract >/dev/null 2>&1 || true; fi".to_string(),
        "if [ -f /etc/ca-certificates/trust-source/anchors/charon-local-root-ca.crt ]; then rm -f /etc/ca-certificates/trust-source/anchors/charon-local-root-ca.crt && trust extract-compat >/dev/null 2>&1 || true; fi".to_string(),
    ]
    .join("\n")
}

pub fn status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    validate_zone_name(zone)?;
    let link_exists = Command::new("ip")
        .args(["link", "show", DUMMY_IFACE])
        .output()
        .is_ok_and(|o| o.status.success());

    let domain_out = Command::new("resolvectl")
        .args(["domain", DUMMY_IFACE])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let installed = link_exists && domain_out.contains(&format!("~{zone}"));
    Ok(SplitDnsStatus {
        backend: "linux-systemd-resolved".to_string(),
        zone: zone.to_string(),
        installed,
        managed_by_charon: installed,
        detail: if installed {
            domain_out
        } else {
            format!("systemd-resolved routing domain (~{zone} on {DUMMY_IFACE})")
        },
    })
}

pub fn install(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    ensure_linux_tools()?;
    let script = build_install_dns_script(zone, ip, port);
    run_linux_privileged(&script, allow_gui_prompt)
}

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
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    ensure_linux_tools()?;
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
    );
    state::append_log(
        "INFO",
        &format!(
            "Linux 开启校园通道: zone={zone}, dns={dns_ip}:{dns_port}, ferry={ferry_ip}:80 -> 127.0.0.1:{http_target_port}, https={https_target_port:?}"
        ),
    );
    run_linux_privileged(&script, allow_gui_prompt)
}

pub fn cleanup(zone: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    let link_exists = Command::new("ip")
        .args(["link", "show", DUMMY_IFACE])
        .output()
        .is_ok_and(|o| o.status.success());
    if !link_exists {
        return Ok(());
    }
    let script = build_cleanup_shell_script();
    state::append_log("INFO", &format!("Linux 清理校园通道: zone={zone}"));
    run_linux_privileged(&script, allow_gui_prompt)
}

fn autostart_file_path() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".config").join("autostart").join(DESKTOP_FILE)
}

pub fn autostart_enabled() -> bool {
    autostart_file_path().exists()
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    let path = autostart_file_path();
    if !enabled {
        match fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(CharonError::PlatformDns(format!(
                    "移除 Linux 开机自启配置失败: {err}"
                )));
            }
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CharonError::PlatformDns(format!("创建 autostart 目录失败: {e}")))?;
    }
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=Charon\nComment=XJTU Olympus Private DNS & Campus Ferry\nExec=\"{}\"\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exe_path.display()
    );
    fs::write(&path, content)
        .map_err(|e| CharonError::PlatformDns(format!("写入 Linux 开机自启配置失败: {e}")))
}

fn ensure_linux_tools() -> Result<(), CharonError> {
    let has_resolvectl = Command::new("resolvectl")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_resolvectl {
        return Err(CharonError::PlatformDns(
            "未检测到 systemd-resolved (resolvectl)，请启用 systemd-resolved 或使用无 UI 代理模式"
                .into(),
        ));
    }
    Ok(())
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
}

fn run_linux_privileged(script: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    if is_root() {
        let out = Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .map_err(|e| CharonError::PlatformDns(format!("执行 Linux 网络配置脚本失败: {e}")))?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        state::append_log("ERROR", &format!("Linux root 脚本执行失败:\n{stderr}"));
        return Err(CharonError::PlatformDns(
            "系统网络配置失败，请点击「查看日志」排查".into(),
        ));
    }

    if allow_gui_prompt {
        let out = Command::new("pkexec")
            .args(["/bin/sh", "-c", script])
            .output()
            .map_err(|e| {
                CharonError::PlatformDns(format!(
                    "无法调用 pkexec 申请管理员权限（可改用 sudo 运行 charon daemon）: {e}"
                ))
            })?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        state::append_log("ERROR", &format!("pkexec 执行失败:\n{stderr}"));
        if stderr.contains("dismissed") || out.status.code() == Some(126) {
            return Err(CharonError::PlatformDns("已取消管理员授权".into()));
        }
        return Err(CharonError::PlatformDns(
            "系统网络配置失败，请点击「查看日志」排查".into(),
        ));
    }

    Err(CharonError::PlatformDns(
        "配置 Linux systemd-resolved Split DNS 需要 root 权限，请使用 sudo 运行".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_and_cleanup_scripts_pass_posix_sh_syntax_check() {
        let enable = build_enable_shell_script(
            "hub.xjtu.cn",
            Ipv4Addr::LOCALHOST,
            15353,
            Ipv4Addr::new(127, 0, 254, 1),
            54321,
            Some(54322),
            Some(Path::new("/tmp/charon-root-ca.crt")),
            Path::new("/usr/local/bin/charon"),
            12345,
            Path::new("/tmp/charon.alive"),
        );
        let out = Command::new("/bin/sh")
            .args(["-n", "-c", &enable])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "linux enable script invalid: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let cleanup = build_cleanup_shell_script();
        let out2 = Command::new("/bin/sh")
            .args(["-n", "-c", &cleanup])
            .output()
            .unwrap();
        assert!(
            out2.status.success(),
            "linux cleanup script invalid: {}",
            String::from_utf8_lossy(&out2.stderr)
        );
    }
}
