//! 系统接入前的只读检查。不会联网、请求提权、写配置或申请端口。
use crate::{
    CharonError,
    platform::{state, validate_zone_name},
};
use std::{fs, io, path::Path};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Blocker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
}

impl Finding {
    fn new(severity: Severity, code: &'static str, message: String) -> Self {
        Self {
            severity,
            code,
            message,
        }
    }
}

#[derive(Debug)]
pub struct Report {
    pub findings: Vec<Finding>,
}

impl Report {
    /// 仅表明已检查项没有阻断风险，不能据此推断 TUN、浏览器或端口一定可用。
    pub fn ensure_allowed(&self) -> Result<(), CharonError> {
        if let Some(issue) = self
            .findings
            .iter()
            .find(|f| f.severity == Severity::Blocker)
        {
            return Err(CharonError::PlatformDns(format!(
                "{} {}",
                issue.code, issue.message
            )));
        }
        Ok(())
    }
}

fn occupied(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// 检查指定 Zone 的系统接入风险。同步执行，异步调用方应使用阻塞线程池。
pub fn inspect(zone: &str) -> Result<Report, CharonError> {
    validate_zone_name(zone)?;
    let mut findings = Vec::new();
    if occupied(&state::state_file_path()) {
        findings.push(Finding::new(
            Severity::Blocker,
            "state.pending",
            "存在运行中、待恢复或无法读取的接入记录。请先检查 charon dns status，勿重复启用。"
                .into(),
        ));
    }
    #[cfg(target_os = "macos")]
    findings.extend(macos::inspect(zone));
    #[cfg(target_os = "windows")]
    findings.extend(windows::inspect(zone));
    #[cfg(target_os = "linux")]
    {
        if occupied(Path::new("/sys/class/net/charon0")) {
            findings.push(Finding::new(
                Severity::Blocker,
                "linux.interface_conflict",
                "charon0 接口已存在，不能接管。".into(),
            ));
        }
        findings.push(Finding::new(
            Severity::Warning,
            "linux.proxy_unknown",
            "未检查桌面代理和其他接口的 DNS 规则。".into(),
        ));
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    findings.push(Finding::new(
        Severity::Blocker,
        "platform.unsupported",
        "当前平台不支持系统接入。".into(),
    ));
    Ok(Report { findings })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn warnings_do_not_mask_blockers() {
        let mut report = Report {
            findings: vec![Finding::new(
                Severity::Warning,
                "test.warning",
                String::new(),
            )],
        };
        assert!(report.ensure_allowed().is_ok());
        report
            .findings
            .push(Finding::new(Severity::Blocker, "test.block", String::new()));
        assert!(report.ensure_allowed().is_err());
    }
    #[test]
    fn reject_invalid_zone_before_platform_inspection() {
        for name in [
            "-bad.test",
            "bad-.test",
            "../etc/resolver",
            &format!("{}.test", "a".repeat(64)),
        ] {
            assert!(inspect(name).is_err());
        }
    }
}
