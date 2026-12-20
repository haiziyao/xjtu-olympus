use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::{SplitDnsStatus, state, validate_zone_name};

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

fn hidden_command(program: &str) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = cmd;
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    {
        cmd
    }
}

// HKCU 只能由原用户会话更新。仅记录实际新增项，清理时重新读取当前列表。
fn bypass_script(zone: &str, ferry_ip: Ipv4Addr, remove: bool) -> String {
    let prefix = format!(
        r#"$ErrorActionPreference = 'Stop'
$owner = 'HKCU:\Software\XJTU-Olympus\Charon\Bypass'
$key = {zone}
$allowed = @({zone}, {wildcard}, {ip})
$reg = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$cur = (Get-ItemProperty -LiteralPath $reg).ProxyOverride
$items = @()
if ($null -ne $cur) {{ $items = @($cur -split ';') }}
$record = $null
if (Test-Path -LiteralPath $owner) {{ $record = (Get-ItemProperty -LiteralPath $owner).$key }}
"#,
        zone = ps_quote(zone),
        wildcard = ps_quote(&format!("*.{zone}")),
        ip = ps_quote(&ferry_ip.to_string())
    );
    let edit = if remove {
        r#"if ($null -eq $record) { exit 0 }
$owned = $record | ConvertFrom-Json
$kept = [Collections.Generic.List[string]]::new()
foreach ($item in $items) { $kept.Add($item) }
foreach ($entry in $owned.added) {
    if ($allowed -cnotcontains $entry) { throw 'Invalid bypass ownership record' }
    [void]$kept.Remove($entry)
}
if ($kept.Count -ne $items.Count) {
    if ((Get-ItemProperty -LiteralPath $reg).ProxyOverride -cne $cur) { throw 'ProxyOverride changed' }
    if ($kept.Count -eq 0 -and $owned.absent) {
        Remove-ItemProperty -LiteralPath $reg -Name ProxyOverride
    } else {
        Set-ItemProperty -LiteralPath $reg -Name ProxyOverride -Value ($kept -join ';')
    }
}
Remove-ItemProperty -LiteralPath $owner -Name $key"#
    } else {
        r#"if ($null -ne $record) { throw 'Previous bypass record pending cleanup' }
$existing = @($items | ForEach-Object { $_.Trim() })
$added = @($allowed | Where-Object { $existing -notcontains $_ })
if ($added.Count -eq 0) { exit 0 }
if (!(Test-Path -LiteralPath $owner)) { New-Item -Path $owner -Force | Out-Null }
$record = @{added=$added; absent=($null -eq $cur)} | ConvertTo-Json -Compress
New-ItemProperty -LiteralPath $owner -Name $key -PropertyType String -Value $record | Out-Null
try {
    if ((Get-ItemProperty -LiteralPath $reg).ProxyOverride -cne $cur) { throw 'ProxyOverride changed' }
    Set-ItemProperty -LiteralPath $reg -Name ProxyOverride -Value (($items + $added) -join ';')
} catch {
    Remove-ItemProperty -LiteralPath $owner -Name $key
    throw
}"#
    };
    prefix + edit
}

fn apply_channel(
    script: &str,
    allow_gui_prompt: bool,
    zone: &str,
    ip: Ipv4Addr,
    manage_bypass: bool,
) -> Result<(), CharonError> {
    run_elevated_powershell(script, allow_gui_prompt)?;
    if manage_bypass {
        run_user_powershell(&bypass_script(zone, ip, false))?;
    }
    Ok(())
}

fn build_install_nrpt_ps(zone: &str, nameserver: Ipv4Addr) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
foreach ($rule in (Get-DnsClientNrptRule)) {{
    if (@($rule.Namespace) -contains {zone} -or @($rule.Namespace) -contains {dot_zone}) {{
        throw 'Zone already has an NRPT rule'
    }}
}}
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
        let ca = ps_quote(&ca_path.to_string_lossy());
        let key = ps_quote(zone);
        format!(
            r#"
$owner = 'HKLM:\SOFTWARE\XJTU-Olympus\Charon\TrustedRoots'
$key = {key}
$cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new({ca})
$thumb = $cert.Thumbprint
if (!(Test-Path -LiteralPath ("Cert:\LocalMachine\Root\" + $thumb))) {{
    if (!(Test-Path -LiteralPath $owner)) {{ New-Item -Path $owner -Force | Out-Null }}
    New-ItemProperty -LiteralPath $owner -Name $key -PropertyType String -Value $thumb | Out-Null
    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
    try {{
        $store.Open('ReadWrite')
        $store.Add($cert)
    }} finally {{
        $store.Close()
    }}
}}"#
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

fn build_cleanup_nrpt_ps(zone: &str) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq {sentinel} -and @($_.Namespace).Count -eq 1 -and @($_.Namespace)[0] -in @({zone}, {dot_zone}) }} | Remove-DnsClientNrptRule -Force
$owner = 'HKLM:\SOFTWARE\XJTU-Olympus\Charon\TrustedRoots'
$key = {zone}
if (Test-Path -LiteralPath $owner) {{
    $thumb = (Get-ItemProperty -LiteralPath $owner).$key
    if ($null -ne $thumb) {{
        if ($thumb -notmatch '^[0-9A-F]{{40}}$') {{ throw 'Invalid certificate ownership record' }}
        $path = "Cert:\LocalMachine\Root\" + $thumb
        if (Test-Path -LiteralPath $path) {{ Remove-Item -LiteralPath $path }}
        Remove-ItemProperty -LiteralPath $owner -Name $key
    }}
}}
Clear-DnsClientCache"#,
        sentinel = ps_quote(NRPT_SENTINEL),
        zone = ps_quote(zone),
        dot_zone = ps_quote(&format!(".{zone}")),
    )
}

pub fn status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    validate_zone_name(zone)?;
    let script = format!(
        "(Get-DnsClientNrptRule | Where-Object {{ $_.Comment -eq {} -and @($_.Namespace).Count -eq 1 -and @($_.Namespace)[0] -in @({}, {}) }} | Measure-Object).Count",
        ps_quote(NRPT_SENTINEL),
        ps_quote(zone),
        ps_quote(&format!(".{zone}"))
    );
    let out = hidden_command("powershell")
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
    manage_bypass: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    let script = build_install_nrpt_ps(zone, ip);
    apply_channel(&script, allow_gui_prompt, zone, ip, manage_bypass)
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
    manage_bypass: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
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
    apply_channel(&script, allow_gui_prompt, zone, ferry_ip, manage_bypass)
}

pub fn cleanup(
    zone: &str,
    saved_ferry_ip: Option<Ipv4Addr>,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;
    let ferry_ip = saved_ferry_ip.unwrap_or(FERRY_LOOPBACK_IP);
    let script = build_cleanup_nrpt_ps(zone);
    state::append_log("INFO", &format!("Windows 清理校园通道: zone={zone}"));
    run_elevated_powershell(&script, allow_gui_prompt)?;
    run_user_powershell(&bypass_script(zone, ferry_ip, true))
}

pub fn autostart_enabled() -> bool {
    hidden_command("reg")
        .args(["query", AUTOSTART_REG_KEY, "/v", AUTOSTART_REG_NAME])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    if !enabled {
        let _ = hidden_command("reg")
            .args(["delete", AUTOSTART_REG_KEY, "/v", AUTOSTART_REG_NAME, "/f"])
            .output();
        return Ok(());
    }
    let quoted = format!("\"{}\"", exe_path.display());
    let out = hidden_command("reg")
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
        Err(CharonError::PlatformDns(
            "写入 Windows 自启注册表失败".into(),
        ))
    }
}

fn run_user_powershell(script: &str) -> Result<(), CharonError> {
    execute_powershell(script, false)
}

fn execute_powershell(script: &str, elevation: bool) -> Result<(), CharonError> {
    let encoded = encode_ps_utf16le(script);
    let out = hidden_command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()
        .map_err(|e| CharonError::PlatformDns(format!("调用 PowerShell 失败: {e}")))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(1223 | 740) if elevation => Err(CharonError::AuthorizationDenied),
        code => Err(CharonError::PlatformDns(format!(
            "Windows 网络配置操作失败，退出码 {code:?}，请检查通道状态"
        ))),
    }
}

fn elevation_script(script: &str, allow_gui_prompt: bool) -> String {
    let launch = if allow_gui_prompt {
        format!(
            r#"try {{
    $p = Start-Process -FilePath "$PSHOME\powershell.exe" -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile','-NonInteractive','-EncodedCommand','{}')
    exit $p.ExitCode
}} catch {{
    $e = $_.Exception
    while ($null -ne $e) {{
        if ($e.NativeErrorCode -eq 1223 -or ($e.HResult -band 65535) -eq 1223) {{ exit 1223 }}
        $e = $e.InnerException
    }}
    exit 1
}}"#,
            encode_ps_utf16le(script)
        )
    } else {
        "exit 740".to_string()
    };
    format!(
        r#"$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {{
    {script}
    exit 0
}}
{launch}"#
    )
}

fn run_elevated_powershell(script: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    execute_powershell(&elevation_script(script, allow_gui_prompt), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nrpt_and_certificate_cleanup_are_scoped() {
        let install = build_install_nrpt_ps("lab.test", Ipv4Addr::LOCALHOST);
        assert!(!install.contains("Remove-DnsClientNrptRule"));
        let cleanup = build_cleanup_nrpt_ps("lab.test");
        assert!(cleanup.contains(NRPT_SENTINEL));
        assert!(cleanup.contains("-in @('lab.test', '.lab.test')"));
        assert!(cleanup.contains("^[0-9A-F]{40}$"));
        assert!(!cleanup.contains("Subject -like"));
    }

    #[test]
    fn no_implicit_elevation_or_retry() {
        let silent = elevation_script("exit 0", false);
        assert!(!silent.contains("RunAs"));
        assert!(silent.contains("exit 740"));
        let interactive = elevation_script("exit 0", true);
        assert_eq!(interactive.matches("-Verb RunAs").count(), 1);
        assert!(interactive.contains("exit 1223"));
    }

    #[test]
    fn cleanup_requires_a_record_and_removes_only_owned_entries() {
        let cleanup = bypass_script("lab.test", Ipv4Addr::LOCALHOST, true);
        assert!(cleanup.contains("if ($null -eq $record) { exit 0 }"));
        assert!(cleanup.contains("foreach ($entry in $owned.added)"));
        assert!(cleanup.contains("$allowed -cnotcontains $entry"));
        assert!(!cleanup.contains("127.0.254.1"));
    }
}
