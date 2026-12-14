use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, state, validate_zone_name};
use crate::tls::LOCAL_CA_COMMON_NAME;

pub const NRPT_SENTINEL: &str = "Managed by XJTU-Olympus Charon";
const AUTOSTART_REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_REG_NAME: &str = "XJTU-Olympus-Charon";

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn encode_ps_utf16le(script: &str) -> String {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    STANDARD.encode(utf16)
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

fn build_add_bypass_ps(zone: &str, ferry_ip: Ipv4Addr) -> String {
    format!(
        r#"$reg = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$cur = (Get-ItemProperty -Path $reg -Name ProxyOverride -ErrorAction SilentlyContinue).ProxyOverride
$items = @()
if ($cur) {{ $items = @($cur -split ';' | Where-Object {{ $_ -and $_.Trim() -ne '' }}) }}
foreach ($entry in @({z}, {wz}, {ip})) {{
    if (-not ($items | Where-Object {{ $_.ToLowerInvariant() -eq $entry.ToLowerInvariant() }})) {{
        $items += $entry
    }}
}}
Set-ItemProperty -Path $reg -Name ProxyOverride -Value ($items -join ';')"#,
        z = ps_quote(zone),
        wz = ps_quote(&format!("*.{zone}")),
        ip = ps_quote(&ferry_ip.to_string()),
    )
}

fn build_remove_bypass_ps(zone: &str, ferry_ip: Ipv4Addr) -> String {
    format!(
        r#"$reg = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$cur = (Get-ItemProperty -Path $reg -Name ProxyOverride -ErrorAction SilentlyContinue).ProxyOverride
if ($cur) {{
    $drop = @({z}, {wz}, {ip}, {def_ip}) | ForEach-Object {{ $_.ToLowerInvariant() }}
    $kept = @($cur -split ';' | Where-Object {{ $_ -and ($drop -notcontains $_.Trim().ToLowerInvariant()) }})
    Set-ItemProperty -Path $reg -Name ProxyOverride -Value ($kept -join ';')
}}"#,
        z = ps_quote(zone),
        wz = ps_quote(&format!("*.{zone}")),
        ip = ps_quote(&ferry_ip.to_string()),
        def_ip = ps_quote(&FERRY_LOOPBACK_IP.to_string()),
    )
}

fn build_install_nrpt_ps(zone: &str, nameserver: Ipv4Addr) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq {sentinel} }} | Remove-DnsClientNrptRule -Force -ErrorAction SilentlyContinue
Add-DnsClientNrptRule -Namespace {dot_zone} -NameServers {ns} -Comment {sentinel} | Out-Null
Add-DnsClientNrptRule -Namespace {zone} -NameServers {ns} -Comment {sentinel} | Out-Null
Clear-DnsClientCache"#,
        sentinel = ps_quote(NRPT_SENTINEL),
        dot_zone = ps_quote(&format!(".{zone}")),
        zone = ps_quote(zone),
        ns = ps_quote(&nameserver.to_string()),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_enable_ps_script(
    zone: &str,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
    https_target_port: Option<u16>,
    ca_cert_path: Option<&Path>,
    bridge_exe: &Path,
    owner_pid: u32,
    token_path: &Path,
) -> String {
    let nrpt = build_install_nrpt_ps(zone, ferry_ip);
    let ca_block = if let Some(ca_path) = ca_cert_path {
        let cn = ps_quote(&format!("*{LOCAL_CA_COMMON_NAME}*"));
        let ca = ps_quote(&ca_path.to_string_lossy());
        format!(
            "\nGet-ChildItem Cert:\\LocalMachine\\Root | Where-Object {{ $_.Subject -like {cn} }} | Remove-Item -ErrorAction SilentlyContinue\ncertutil -addstore -f Root {ca} | Out-Null"
        )
    } else {
        String::new()
    };
    let exe = ps_quote(&bridge_exe.to_string_lossy());
    let tok = ps_quote(&token_path.to_string_lossy());
    let tcp_listen = ps_quote(&format!("{ferry_ip}:80"));
    let tcp_target = ps_quote(&format!("127.0.0.1:{http_target_port}"));
    let mut arg_list = vec![
        "'--internal-port-bridge'".to_string(),
        tcp_listen,
        tcp_target,
        format!("'{owner_pid}'"),
        tok,
    ];
    if let Some(hp) = https_target_port {
        arg_list.push("'--tcp'".to_string());
        arg_list.push(ps_quote(&format!("{ferry_ip}:443")));
        arg_list.push(ps_quote(&format!("127.0.0.1:{hp}")));
    }
    arg_list.push("'--udp'".to_string());
    arg_list.push(ps_quote(&format!("{ferry_ip}:53")));
    arg_list.push(ps_quote(&format!("127.0.0.1:{dns_port}")));

    format!(
        r#"{nrpt}{ca_block}
Start-Process -FilePath {exe} -WindowStyle Hidden -ArgumentList @({args})"#,
        args = arg_list.join(", ")
    )
}

fn build_cleanup_nrpt_ps() -> String {
    format!(
        r#"Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq {sentinel} }} | Remove-DnsClientNrptRule -Force -ErrorAction SilentlyContinue
Get-ChildItem Cert:\LocalMachine\Root | Where-Object {{ $_.Subject -like {cn} }} | Remove-Item -ErrorAction SilentlyContinue
Clear-DnsClientCache"#,
        sentinel = ps_quote(NRPT_SENTINEL),
        cn = ps_quote(&format!("*{LOCAL_CA_COMMON_NAME}*")),
    )
}

pub fn status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    validate_zone_name(zone)?;
    let script = format!(
        "(Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq {} }} | Measure-Object).Count",
        ps_quote(NRPT_SENTINEL)
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .ok();
    let count: usize = out
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let installed = count > 0;
    Ok(SplitDnsStatus {
        backend: "windows-nrpt".to_string(),
        zone: zone.to_string(),
        installed,
        managed_by_charon: installed,
        detail: format!("Windows NRPT rules ({count} managed)"),
    })
}

pub fn install(
    zone: &str,
    ip: Ipv4Addr,
    _port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    let _ = run_user_powershell(&build_add_bypass_ps(zone, ip));
    let script = build_install_nrpt_ps(zone, ip);
    run_elevated_powershell(&script, allow_gui_prompt)
}

#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel(
    zone: &str,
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
    // HKCU 代理绕过在当前用户会话下直接写入（无需提权，且不会写到管理员账号的 HKCU）
    if let Err(err) = run_user_powershell(&build_add_bypass_ps(zone, ferry_ip)) {
        state::append_log("WARN", &format!("更新 Windows 代理绕过列表提示: {err}"));
    }

    let script = build_enable_ps_script(
        zone,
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
            "Windows 开启校园通道: zone={zone}, nrpt={ferry_ip}:53 -> 127.0.0.1:{dns_port}, ferry={ferry_ip}:80 -> 127.0.0.1:{http_target_port}, https={https_target_port:?}"
        ),
    );
    run_elevated_powershell(&script, allow_gui_prompt)
}

pub fn cleanup(
    zone: &str,
    saved_ferry_ip: Option<Ipv4Addr>,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    let ferry_ip = saved_ferry_ip.unwrap_or(FERRY_LOOPBACK_IP);
    let _ = run_user_powershell(&build_remove_bypass_ps(zone, ferry_ip));
    let script = build_cleanup_nrpt_ps();
    state::append_log("INFO", &format!("Windows 清理校园通道: zone={zone}"));
    run_elevated_powershell(&script, allow_gui_prompt)
}

pub fn autostart_enabled() -> bool {
    Command::new("reg")
        .args(["query", AUTOSTART_REG_KEY, "/v", AUTOSTART_REG_NAME])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    if !enabled {
        let _ = Command::new("reg")
            .args(["delete", AUTOSTART_REG_KEY, "/v", AUTOSTART_REG_NAME, "/f"])
            .output();
        return Ok(());
    }
    let quoted = format!("\"{}\"", exe_path.display());
    let out = Command::new("reg")
        .args([
            "add",
            AUTOSTART_REG_KEY,
            "/v",
            AUTOSTART_REG_NAME,
            "/t",
            "REG_SZ",
            "/d",
            &quoted,
            "/f",
        ])
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("写入 Windows 开机自启失败: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(CharonError::PlatformDns("写入 Windows 自启注册表失败".into()))
    }
}

fn is_elevated() -> bool {
    Command::new("net")
        .arg("session")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_user_powershell(script: &str) -> Result<(), CharonError> {
    let encoded = encode_ps_utf16le(script);
    let out = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded])
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("调用 PowerShell 失败: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(CharonError::PlatformDns(stderr))
    }
}

fn run_elevated_powershell(script: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    let encoded = encode_ps_utf16le(script);
    if is_elevated() {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded])
            .output()
            .map_err(|e| CharonError::PlatformDns(format!("执行 PowerShell 失败: {e}")))?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        state::append_log("ERROR", &format!("Windows 管理员脚本失败:\n{stderr}"));
        return Err(CharonError::PlatformDns(
            "Windows 网络配置失败，请点击「查看日志」排查".into(),
        ));
    }

    if !allow_gui_prompt {
        return Err(CharonError::PlatformDns(
            "配置 Windows NRPT Split DNS 需要管理员权限，请以管理员身份运行终端".into(),
        ));
    }

    let launcher = format!(
        "$p = Start-Process powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded}'); exit $p.ExitCode"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &launcher])
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("触发 Windows UAC 失败: {e}")))?;

    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        state::append_log("ERROR", &format!("Windows UAC 脚本失败:\n{stderr}"));
        if stderr.contains("canceled") || stderr.contains("取消") {
            return Err(CharonError::PlatformDns("已取消管理员授权".into()));
        }
        Err(CharonError::PlatformDns(
            "Windows 网络配置失败，请点击「查看日志」排查".into(),
        ))
    }
}
