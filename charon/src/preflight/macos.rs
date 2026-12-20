use super::{Finding, Severity};
use std::{fs, io, path::Path, process::Command};

/// 调用方预先校验 zone。只读元数据，避免跟随已有的 resolver 符号链接。
pub(super) fn inspect(zone: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let directory = Path::new("/etc/resolver");
    let result = match fs::symlink_metadata(directory) {
        Ok(meta) if meta.is_dir() => fs::symlink_metadata(directory.join(zone)).map(|_| ()),
        Ok(_) => Ok(()), // 非目录或目录本身是链接，不能安全写入
        Err(e) => Err(e),
    };
    if let Some(conflict) = resolver_conflict(result) {
        findings.push(conflict);
    }

    // 不传递原始输出或错误文本，其中可能含代理地址、PAC URL 等私有信息。
    let proxy = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| parse_proxy(&text, zone));
    match proxy {
        None => findings.push(Finding::new(
            Severity::Warning,
            "macos.proxy_unknown",
            "无法确认系统代理及绕过规则，请检查当前网络配置。".into(),
        )),
        Some(Proxy::Automatic) => findings.push(Finding::new(
            Severity::Warning,
            "macos.proxy_auto",
            "系统启用了自动代理，无法从静态绕过列表确认私有域名是否直连。".into(),
        )),
        Some(Proxy::MissingBypass) => findings.push(Finding::new(
            Severity::Warning,
            "macos.proxy_bypass_missing",
            format!("系统代理绕过列表未同时包含 {zone} 和 *.{zone}，浏览器可能无法访问本地入口。"),
        )),
        Some(Proxy::Disabled | Proxy::Bypassed) => {}
    }
    findings
}

fn resolver_conflict(result: io::Result<()>) -> Option<Finding> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Ok(()) => Some(Finding::new(
            Severity::Blocker,
            "macos.resolver_conflict",
            "私有域名的解析配置已存在或目录不安全，不能覆盖。".into(),
        )),
        Err(_) => Some(Finding::new(
            Severity::Blocker,
            "macos.resolver_unknown",
            "无法确认私有域名的解析配置是否存在，暂停系统接入。".into(),
        )),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Proxy {
    Disabled,
    Automatic,
    MissingBypass,
    Bypassed,
}

// 只识别顶层字典。作用域各异的规则不能合并推断为全局绕过。
fn parse_proxy(text: &str, zone: &str) -> Option<Proxy> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    if lines.next()? != "<dictionary> {" {
        return None;
    }
    let mut manual = false;
    let mut automatic = false;
    let mut apex = false;
    let mut wildcard = false;
    let mut in_list = false;
    for line in lines.by_ref() {
        if line == "}" {
            if in_list {
                in_list = false;
                continue;
            }
            if lines.next().is_some() {
                return None;
            }
            return Some(if automatic {
                Proxy::Automatic
            } else if !manual {
                Proxy::Disabled
            } else if apex && wildcard {
                Proxy::Bypassed
            } else {
                Proxy::MissingBypass
            });
        }
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        if in_list {
            key.trim().parse::<usize>().ok()?;
            apex |= value.eq_ignore_ascii_case(zone);
            wildcard |= value
                .strip_prefix("*.")
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(zone));
            continue;
        }
        let flag = || match value {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        };
        match key.trim() {
            "HTTPEnable" | "HTTPSEnable" | "SOCKSEnable" => manual |= flag()?,
            "ProxyAutoConfigEnable" | "ProxyAutoDiscoveryEnable" => automatic |= flag()?,
            "ExceptionsList" if value == "<array> {" => in_list = true,
            "ExceptionsList" => return None,
            _ if value.ends_with('{') => return None,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absent_resolvers_can_be_created() {
        assert!(resolver_conflict(Ok(())).is_some());
        assert!(resolver_conflict(Err(io::ErrorKind::PermissionDenied.into())).is_some());
        assert!(resolver_conflict(Err(io::ErrorKind::NotFound.into())).is_none());
    }

    #[test]
    fn manual_proxies_require_both_exceptions() {
        for key in ["HTTPEnable", "HTTPSEnable", "SOCKSEnable"] {
            let input = format!(
                "<dictionary> {{\n{key} : 1\nExceptionsList : <array> {{\n0 : *.LAB.test\n1 : lab.test\n}}\n}}"
            );
            assert_eq!(parse_proxy(&input, "lab.test"), Some(Proxy::Bypassed));
            assert_eq!(
                parse_proxy(&input, "other.test"),
                Some(Proxy::MissingBypass)
            );
            assert_eq!(
                parse_proxy(&input.replace("1 : lab.test", "1 : localhost"), "lab.test"),
                Some(Proxy::MissingBypass)
            );
            assert_eq!(
                parse_proxy(&input.replace("*.LAB.test", "localhost"), "lab.test"),
                Some(Proxy::MissingBypass)
            );
        }
    }

    #[test]
    fn automatic_and_unknown_are_distinct_from_disabled() {
        for key in ["ProxyAutoConfigEnable", "ProxyAutoDiscoveryEnable"] {
            let input = format!("<dictionary> {{\n{key} : 1\n}}");
            assert_eq!(parse_proxy(&input, "lab.test"), Some(Proxy::Automatic));
        }
        assert_eq!(
            parse_proxy("<dictionary> {\nHTTPEnable : 0\n}", "lab.test"),
            Some(Proxy::Disabled)
        );
        for bad in [
            "",
            "<dictionary> {\nHTTPEnable : 1",
            "<dictionary> {\nHTTPEnable : maybe\n}",
            "<dictionary> {\n__SCOPED__ : <dictionary> {\n}\n}",
        ] {
            assert_eq!(parse_proxy(bad, "lab.test"), None);
        }
    }
}
