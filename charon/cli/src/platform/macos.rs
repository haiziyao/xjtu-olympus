use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::state::BypassChange;
use crate::platform::{SplitDnsStatus, state, validate_zone_name};

pub const SENTINEL: &str = "# Managed by XJTU-Olympus Charon";
const LAUNCH_AGENT_LABEL: &str = "cn.xjtu-launcher.charon";
const BRIDGE_LAUNCHD_LABEL: &str = "cn.xjtu-launcher.charon-bridge";

fn resolver_path(zone: &str) -> Result<PathBuf, CharonError> {
    validate_zone_name(zone)?;
    Ok(PathBuf::from("/etc/resolver").join(zone))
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

fn bypass_error() -> CharonError {
    CharonError::PlatformDns("无法可靠读取系统代理绕过列表，未覆盖原配置".into())
}

fn networksetup(args: &[&str]) -> Result<String, CharonError> {
    let out = Command::new("/usr/sbin/networksetup")
        .args(args)
        .output()
        .map_err(|_| bypass_error())?;
    if !out.status.success() {
        return Err(bypass_error());
    }
    let text = String::from_utf8(out.stdout).map_err(|_| bypass_error())?;
    if text.trim().is_empty() {
        return Err(bypass_error());
    }
    Ok(text.trim_end_matches('\n').to_owned())
}

fn parse_domains(raw: &str) -> Result<Vec<String>, CharonError> {
    if raw.starts_with("There aren't any bypass domains set on ") && !raw.contains('\n') {
        return Ok(Vec::new());
    }
    if raw.is_empty()
        || raw.lines().any(|s| {
            s.is_empty()
                || s.chars().any(char::is_whitespace)
                || s.eq_ignore_ascii_case("Empty")
                || s.starts_with('-')
        })
    {
        return Err(bypass_error());
    }
    Ok(raw.lines().map(str::to_owned).collect())
}

fn missing_domains(current: &[String], required: &[String]) -> Vec<String> {
    required
        .iter()
        .filter(|item| !current.iter().any(|d| d.eq_ignore_ascii_case(item)))
        .cloned()
        .collect()
}

fn remove_owned(current: &[String], owned: &[String]) -> Vec<String> {
    let mut result = current.to_vec();
    for entry in owned {
        if let Some(index) = result.iter().position(|d| d == entry) {
            result.remove(index);
        }
    }
    result
}

fn domain_args(items: &[String]) -> String {
    if items.is_empty() {
        "Empty".into()
    } else {
        items
            .iter()
            .map(|d| shell_quote(d))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Default)]
struct BypassPlan {
    writes: Vec<String>,
    rollback: Vec<String>,
}

impl BypassPlan {
    fn push(&mut self, service: &str, raw: &str, before: &[String], after: &[String]) {
        let svc = shell_quote(service);
        let read = format!("/usr/sbin/networksetup -getproxybypassdomains {svc}");
        let write = format!("/usr/sbin/networksetup -setproxybypassdomains {svc}");
        let index = self.writes.len();
        // 授权期间代理软件可能再次改写配置，写入前重新比对。
        self.writes.push(format!(
            "current=$({read}) && [ \"$current\" = {} ] && {write} {} || exit 1\napplied={}",
            shell_quote(raw),
            domain_args(after),
            index + 1
        ));
        self.rollback.push(format!(
            "if [ \"$applied\" -gt {index} ] && current=$({read}) && [ \"$current\" = {} ]; then {write} {} || true; fi",
            shell_quote(&after.join("\n")), domain_args(before)
        ));
    }

    fn commands(self) -> Vec<String> {
        if self.writes.is_empty() {
            return vec![];
        }
        let mut lines = vec!["applied=0\nrollback_bypass() {".into()];
        lines.extend(self.rollback.into_iter().rev());
        lines.push("}\ntrap rollback_bypass EXIT".into());
        lines.extend(self.writes);
        lines
    }
}

fn plan_add_bypass(
    zone: &str,
    ferry_ip: Ipv4Addr,
    enabled: bool,
) -> Result<(Vec<String>, Vec<BypassChange>), CharonError> {
    if !enabled {
        return Ok((vec![], vec![]));
    }
    let required = [zone.to_owned(), format!("*.{zone}"), ferry_ip.to_string()];
    let services = networksetup(&["-listallnetworkservices"])?;
    let mut plan = BypassPlan::default();
    let mut changes = Vec::new();
    for service in services
        .lines()
        .skip(1)
        .filter(|s| !s.is_empty() && !s.starts_with('*'))
    {
        let raw = networksetup(&["-getproxybypassdomains", service])?;
        let current = parse_domains(&raw)?;
        let entries = missing_domains(&current, &required);
        if entries.is_empty() {
            continue;
        }
        let mut next = current.clone();
        next.extend(entries.iter().cloned());
        plan.push(service, &raw, &current, &next);
        changes.push(BypassChange::Added {
            service: service.to_owned(),
            entries,
        });
    }
    Ok((plan.commands(), changes))
}

fn plan_remove_bypass(
    zone: &str,
    changes: &[BypassChange],
    ferry_ip: Option<Ipv4Addr>,
) -> Result<Vec<String>, CharonError> {
    let allowed = [
        zone.to_owned(),
        format!("*.{zone}"),
        ferry_ip.unwrap_or(FERRY_LOOPBACK_IP).to_string(),
    ];
    let mut plan = BypassPlan::default();
    for change in changes {
        let BypassChange::Added { service, entries } = change else {
            continue;
        };
        if entries.iter().any(|entry| !allowed.contains(entry)) {
            return Err(CharonError::PlatformDns(
                "代理绕过记录与当前通道不匹配".into(),
            ));
        }
        let raw = networksetup(&["-getproxybypassdomains", service])?;
        let current = parse_domains(&raw)?;
        let next = remove_owned(&current, entries);
        if current != next {
            plan.push(service, &raw, &current, &next);
        }
    }
    Ok(plan.commands())
}

fn run_root_script(script: &str) -> Result<(), CharonError> {
    let status = Command::new("/bin/sh")
        .args(["-c", script])
        .status()
        .map_err(|e| CharonError::PlatformDns(format!("执行校园通道脚本失败: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(CharonError::PlatformDns(
            "系统配置操作失败，请检查配置是否被其他程序修改".into(),
        ))
    }
}

fn ownership_header(zone: &str) -> String {
    format!(
        r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
umask 077
owner=/private/var/db/cn.xjtu-launcher.charon-{zone}
resolver=/etc/resolver/{zone}
keychain=/Library/Keychains/System.keychain
certs() {{
    inventory=$(security find-certificate -a -Z "$keychain") || exit 1
    printf '%s\n' "$inventory" | grep -q '^SHA-256 hash:' || exit 1
}}
alias_present() {{
    printf '%s\n' "$interfaces" | awk -v ip="$1" '$1=="inet" && $2==ip {{found=1}} END {{exit !found}}'
}}"#
    )
}

fn begin_install(zone: &str, ip: Ipv4Addr, port: u16) -> String {
    // 原子占用独立目录，崩溃后保留记录，避免以新操作覆盖旧事务。
    format!(
        r#"{}
[ ! -L /etc/resolver ]
[ ! -L "$resolver" ] && [ ! -e "$resolver" ] || exit 1
mkdir -p -m 755 /etc/resolver
mkdir -m 700 "$owner"
set -C
printf '{SENTINEL}\nnameserver {ip}\nport {port}\ntimeout 2\n' > "$owner/expected"
(umask 022; cat "$owner/expected" > "$resolver")
stat -f '%d:%i' "$resolver" > "$owner/resolver-id""#,
        ownership_header(zone)
    )
}

const INSTALL_CERT: &str = r#"
openssl x509 -in "$ca" -outform DER -out "$owner/ca.der"
digest=$(openssl x509 -inform DER -in "$owner/ca.der" -noout -sha256 -fingerprint)
fingerprint=$(printf '%s' "${digest#*=}" | tr -d ':')
printf '%s\n' "$fingerprint" | grep -Eq '^[A-Fa-f0-9]{64}$'
certs
if ! printf '%s\n' "$inventory" | grep -iq "^SHA-256 hash: $fingerprint$"; then
    security add-trusted-cert -d -r trustRoot -k "$keychain" "$owner/ca.der"
    printf '%s\n' "$fingerprint" > "$owner/added-cert"
fi"#;

const REMOVE_CERT: &str = r#"
if [ -f "$owner/added-cert" ]; then
    fingerprint=$(cat "$owner/added-cert")
    printf '%s\n' "$fingerprint" | grep -Eq '^[A-Fa-f0-9]{64}$'
    certs
    if printf '%s\n' "$inventory" | grep -iq "^SHA-256 hash: $fingerprint$"; then
        security remove-trusted-cert -d "$owner/ca.der"
        security delete-certificate -Z "$fingerprint" "$keychain"
    fi
    rm "$owner/added-cert"
fi"#;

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
    let mut lines = vec![begin_install(zone, dns_ip, dns_port)];
    if let Some(ca_path) = ca_cert_path {
        lines.push(format!("ca={}", shell_quote(&ca_path.to_string_lossy())));
        lines.push(INSTALL_CERT.into());
    }
    lines.push(format!(
        r#"
interfaces=$(ifconfig lo0)
if alias_present '{ferry_ip}'; then exit 1; fi
sysctl -n kern.bootsessionuuid > "$owner/boot"
ifconfig lo0 alias {ferry_ip} up
printf '%s\n' '{ferry_ip}' > "$owner/alias"
uuid=$(uuidgen)
job={BRIDGE_LAUNCHD_LABEL}-$uuid"#
    ));
    let mut bridge_cmd = format!(
        "launchctl submit -l \"$job\" -- {} --internal-port-bridge {ferry_ip}:80 127.0.0.1:{http_target_port} {owner_pid} {}",
        shell_quote(&bridge_exe.to_string_lossy()),
        shell_quote(&token_path.to_string_lossy()),
    );
    if let Some(hp) = https_target_port {
        bridge_cmd.push_str(&format!(" --tcp {ferry_ip}:443 127.0.0.1:{hp}"));
    }
    lines.push(bridge_cmd);
    lines.push(r#"printf '%s\n' "$job" > "$owner/bridge""#.into());
    lines.extend(bypass_cmds.iter().cloned());
    lines.push("dscacheutil -flushcache\ntrap - EXIT".to_string());
    lines.join("\n")
}

fn build_cleanup_shell_script(
    zone: &str,
    has_managed_resolver: bool,
    bypass_cmds: &[String],
    remove_alias_ip: Option<Ipv4Addr>,
) -> String {
    let mut lines = vec![
        ownership_header(zone),
        r#"
[ ! -L "$owner" ]
if [ ! -d "$owner" ]; then
    [ ! -e "$resolver" ] && [ ! -L "$resolver" ] || exit 1
    exit 0
fi
[ "$(stat -f '%u:%Lp' "$owner")" = '0:700' ]
[ ! -L /etc/resolver ]
[ ! -L "$resolver" ]"#
            .to_owned(),
    ];
    if has_managed_resolver {
        lines.push(
            r#"
[ -f "$owner/resolver-id" ]
[ "$(stat -f '%d:%i' "$resolver")" = "$(cat "$owner/resolver-id")" ]
cmp -s "$owner/expected" "$resolver"
rm "$resolver""#
                .to_owned(),
        );
    }
    lines.push(r#"[ ! -e "$resolver" ]"#.to_owned());
    if let Some(ip) = remove_alias_ip {
        lines.push(format!(
            r#"
if [ -f "$owner/bridge" ]; then
    job=$(cat "$owner/bridge")
    if launchctl list "$job" >/dev/null 2>&1; then launchctl remove "$job"; fi
    rm "$owner/bridge"
fi
if [ -f "$owner/alias" ]; then
    [ "$(cat "$owner/alias")" = '{ip}' ]
    boot=$(sysctl -n kern.bootsessionuuid)
    interfaces=$(ifconfig lo0)
    if [ "$boot" = "$(cat "$owner/boot")" ] && alias_present '{ip}'; then
        ifconfig lo0 -alias {ip}
    fi
    rm "$owner/alias"
fi"#
        ));
    }
    lines.push(REMOVE_CERT.into());
    lines.extend(bypass_cmds.iter().cloned());
    lines.push(
        r#"dscacheutil -flushcache
rm -f "$owner/expected" "$owner/resolver-id" "$owner/ca.der" "$owner/boot"
rmdir "$owner"
trap - EXIT"#
            .into(),
    );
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
    manage_bypass: bool,
) -> Result<Vec<BypassChange>, CharonError> {
    let path = resolver_path(zone)?;

    if let Ok(existing) = fs::read_to_string(&path)
        && !existing
            .lines()
            .next()
            .is_some_and(|l| l.trim() == SENTINEL)
    {
        return Err(CharonError::PlatformDns(format!(
            "{} 已存在且非 Charon 托管文件，拒绝覆盖",
            path.display()
        )));
    }

    let (bypass_cmds, services) = plan_add_bypass(zone, FERRY_LOOPBACK_IP, manage_bypass)?;
    let mut lines = vec![begin_install(zone, ip, port)];
    lines.extend(bypass_cmds);
    lines.push("dscacheutil -flushcache\ntrap - EXIT".to_string());
    let script = lines.join("\n");

    if is_root() {
        run_root_script(&script)?;
        return Ok(services);
    }

    if allow_gui_prompt {
        run_macos_admin_script(&script)?;
        return Ok(services);
    }

    Err(CharonError::AuthorizationDenied)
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
    manage_bypass: bool,
) -> Result<Vec<BypassChange>, CharonError> {
    let path = resolver_path(zone)?;
    if let Ok(existing) = fs::read_to_string(&path)
        && !existing
            .lines()
            .next()
            .is_some_and(|l| l.trim() == SENTINEL)
    {
        return Err(CharonError::PlatformDns(format!(
            "{} 已存在且非 Charon 托管文件，拒绝覆盖",
            path.display()
        )));
    }

    let (bypass_cmds, services) = plan_add_bypass(zone, ferry_ip, manage_bypass)?;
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
        run_root_script(&script)?;
        return Ok(services);
    }

    if allow_gui_prompt {
        run_macos_admin_script(&script)?;
        return Ok(services);
    }

    Err(CharonError::AuthorizationDenied)
}

/// 一键关闭并彻底清理「校园通道」（幂等：绝不影响非托管配置）
pub fn cleanup(
    zone: &str,
    saved_services: &[BypassChange],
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

    let bypass_cmds = plan_remove_bypass(zone, saved_services, saved_ferry_ip)?;
    let alias_ip = remove_loopback_alias.then_some(saved_ferry_ip.unwrap_or(FERRY_LOOPBACK_IP));

    let script = build_cleanup_shell_script(zone, has_managed_resolver, &bypass_cmds, alias_ip);
    state::append_log("INFO", &format!("准备清理校园通道: zone={zone}"));

    if is_root() {
        run_root_script(&script)?;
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
            return Err(CharonError::AuthorizationDenied);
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
    fn bypass_ownership_preserves_original_and_external_changes() {
        let before = parse_domains("localhost\n*.LAB.test").unwrap();
        let required = [
            "lab.test".to_owned(),
            "*.lab.test".to_owned(),
            "127.0.254.1".to_owned(),
        ];
        let owned = missing_domains(&before, &required);
        assert_eq!(owned, ["lab.test", "127.0.254.1"]);
        let latest =
            parse_domains("localhost\n*.LAB.test\nlab.test\n127.0.254.1\n*.company.test").unwrap();
        assert_eq!(
            remove_owned(&latest, &owned),
            ["localhost", "*.LAB.test", "*.company.test"]
        );
        assert!(missing_domains(&latest, &required).is_empty());
    }

    #[test]
    fn unknown_or_unowned_bypass_is_never_replaced() {
        assert!(parse_domains("").is_err());
        assert!(parse_domains("Error: service missing").is_err());
        assert!(
            parse_domains("There aren't any bypass domains set on Wi-Fi.")
                .unwrap()
                .is_empty()
        );
        let legacy: BypassChange = serde_json::from_str(r#""Wi-Fi""#).unwrap();
        assert!(
            plan_remove_bypass("lab.test", &[legacy], None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            plan_add_bypass("lab.test", FERRY_LOOPBACK_IP, false).unwrap(),
            (vec![], vec![])
        );
    }

    #[test]
    fn concurrent_change_aborts_write_and_reverts_only_applied_service() {
        let mut plan = BypassPlan::default();
        for service in ["Wi-Fi", "USB"] {
            plan.push(service, "before", &["before".into()], &["after".into()]);
        }
        // 仅执行内存中的替身函数，USB 已被外部程序改写。
        let commands = plan
            .commands()
            .join("\n")
            .replace("/usr/sbin/networksetup", "fake_setup");
        assert!(!commands.contains("networksetup"));
        let script = format!(
            r#"set -e
wifi=before
fake_setup() {{
    if [ "$1" = -getproxybypassdomains ]; then
        if [ "$2" = Wi-Fi ]; then echo "$wifi"; else echo external; fi
    else
        echo "$2 $3"
        wifi=$3
    fi
}}
{commands}
trap - EXIT"#
        );
        let result = Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(result.stdout, b"Wi-Fi after\nWi-Fi before\n");
    }

    #[test]
    fn enable_and_cleanup_scripts_pass_posix_sh_syntax_check() {
        let mut plan = BypassPlan::default();
        plan.push(
            "Wi-Fi's",
            "localhost",
            &["localhost".into()],
            &["localhost".into(), "lab.test".into()],
        );
        plan.push("USB", "lab.test", &["lab.test".into()], &[]);
        let bypass = plan.commands();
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
        assert!(enable_script.contains("set -C"));
        assert!(enable_script.contains("mkdir -m 700"));
        assert!(!enable_script.contains("launchctl remove"));
        assert!(!enable_script.contains("delete-certificate"));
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
        assert!(cleanup_script.contains("delete-certificate -Z"));
        assert!(!cleanup_script.contains("delete-certificate -c"));
        assert!(cleanup_script.contains("cmp -s"));
        assert!(cleanup_script.contains("bootsessionuuid"));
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
}
