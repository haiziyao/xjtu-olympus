use super::{Finding, Severity};
use serde::Deserialize;

#[derive(Deserialize)]
struct Snapshot {
    namespaces: Option<Vec<String>>,
    managed: bool,
    proxy: Option<Proxy>,
}

#[derive(Deserialize)]
struct Proxy {
    enabled: bool,
    pac: bool,
    bypass: String,
}

// 不把域名拼进脚本，也不读取 PAC 内容或输出代理地址、PAC URL、错误详情。
#[cfg(windows)]
const PROBE: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$result = @{ namespaces = $null; managed = $false; proxy = $null }
try {
    $rules = @(Get-DnsClientNrptRule)
    $result.managed = @($rules | Where-Object { $_.Comment -eq 'Managed by XJTU-Olympus Charon' }).Count -gt 0
    $effective = @(Get-DnsClientNrptPolicy -Effective)
    $result.namespaces = @(($rules + $effective) | ForEach-Object { $_.Namespace })
} catch {}
try {
    $settings = Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
    $result.proxy = @{
        enabled = $settings.ProxyEnable -eq 1
        pac = -not [string]::IsNullOrWhiteSpace($settings.AutoConfigURL)
        bypass = [string]$settings.ProxyOverride
    }
} catch {}
$result | ConvertTo-Json -Compress -Depth 4
"#;

#[cfg(windows)]
fn read_snapshot() -> Option<Snapshot> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            PROBE,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    // 先读管道，避免大型企业策略填满缓冲区导致子进程等待。
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || serde_json::from_reader(stdout).ok());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return reader.join().ok()?,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(windows)]
pub(super) fn inspect(zone: &str) -> Vec<Finding> {
    evaluate(zone, read_snapshot())
}

fn evaluate(zone: &str, snapshot: Option<Snapshot>) -> Vec<Finding> {
    let mut findings = Vec::new();
    let zone = zone.trim_end_matches('.');
    let Snapshot {
        namespaces,
        managed,
        proxy,
    } = snapshot.unwrap_or(Snapshot {
        namespaces: None,
        managed: false,
        proxy: None,
    });
    match namespaces {
        None => findings.push(Finding::new(
            Severity::Blocker,
            "windows.nrpt_unknown",
            "无法核验 Windows NRPT 规则，暂停系统接入，仍可使用本地代理。".into(),
        )),
        Some(names)
            if names
                .iter()
                .any(|s| s.trim().trim_matches('.').eq_ignore_ascii_case(zone)) =>
        {
            findings.push(Finding::new(
                Severity::Blocker,
                "windows.nrpt_conflict",
                "目标域名已有 NRPT 规则，请先确认现有配置归属。".into(),
            ))
        }
        _ => {}
    }
    // 旧安装流程会删除所有带同一标记的规则，即使它们属于其他 Zone。
    if managed {
        findings.push(Finding::new(
            Severity::Blocker,
            "windows.nrpt_managed",
            "检测到已有 Charon NRPT 规则，请先检查运行实例和残留配置。".into(),
        ));
    }
    let Some(proxy) = proxy else {
        findings.push(Finding::new(
            Severity::Warning,
            "windows.proxy_unknown",
            "无法读取当前用户的 Windows 代理配置。".into(),
        ));
        return findings;
    };
    if proxy.pac {
        findings.push(Finding::new(
            Severity::Warning,
            "windows.proxy_auto",
            "检测到代理自动配置脚本，无法静态确认私有域名是否直连。".into(),
        ));
    }
    if proxy.enabled {
        let covers = |name: &str| {
            proxy
                .bypass
                .split(';')
                .any(|s| s.trim().eq_ignore_ascii_case(name))
        };
        if !covers(zone) || !covers(&format!("*.{zone}")) {
            findings.push(Finding::new(
                Severity::Warning,
                "windows.proxy_bypass_missing",
                "已启用系统代理，未找到同时覆盖根域和子域的显式绕过项。".into(),
            ));
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(data: &str) -> Vec<&'static str> {
        evaluate("lab.test", serde_json::from_str(data).ok())
            .into_iter()
            .map(|f| f.code)
            .collect()
    }

    #[test]
    fn distinguishes_nrpt_suffix_and_unrelated_domain() {
        for name in ["lab.test", ".LAB.test."] {
            let data = format!(r#"{{"namespaces":["{name}"],"managed":false}}"#);
            assert!(check(&data).contains(&"windows.nrpt_conflict"));
        }
        assert!(
            check(
                r#"{"namespaces":[".notlab.test"],"managed":false,
            "proxy":{"enabled":true,"pac":false,"bypass":" LAB.TEST ; *.lab.test "}}"#
            )
            .is_empty()
        );
    }

    #[test]
    fn unknown_policy_and_partial_proxy_exclusions_are_reported() {
        assert_eq!(
            check("invalid"),
            ["windows.nrpt_unknown", "windows.proxy_unknown"]
        );
        assert_eq!(
            check(
                r#"{"namespaces":[],"managed":true,
            "proxy":{"enabled":true,"pac":true,"bypass":"<local>;*.lab.test"}}"#
            ),
            [
                "windows.nrpt_managed",
                "windows.proxy_auto",
                "windows.proxy_bypass_missing"
            ]
        );
    }
}
