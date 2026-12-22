//! 仅识别已验证的 WebVPN 页面包装。保留站点原本的脚本，不执行或拼接网关脚本。
use super::{Code, Endpoint, Url};

fn unwrap_script(code: &str) -> Option<&str> {
    let body = code.trim().strip_prefix("vpn_eval((function(){")?;
    let (original, suffix) = body.rsplit_once('}')?;
    let slice = suffix
        .trim_start()
        .strip_prefix(").toString().slice(")?
        .strip_suffix("),\"\");")?;
    let (start, end) = slice.split_once(',')?;
    if !matches!(start.trim(), "11" | "12" | "13") || !matches!(end.trim(), "-1" | "-2") {
        return None;
    }
    Some(original)
}

fn scripts(mut input: &str) -> Result<String, Code> {
    let mut output = String::with_capacity(input.len());
    while let Some((prefix, script)) = input.split_once("<script") {
        output.push_str(prefix);
        let Some((tag, tail)) = script.split_once('>') else {
            return Err(Code::BAD_GATEWAY);
        };
        let (body, rest) = tail.split_once("</script>").ok_or(Code::BAD_GATEWAY)?;
        input = rest;
        if tag.trim().is_empty()
            && body.trim_start().starts_with("var __vpn_")
            && body.contains("__vpn_js_file")
            && body.contains("__vpn_host_crypt")
        {
            continue;
        }
        if tag
            .trim_start()
            .starts_with("src=\"/wengine-vpn/js/main.js?")
            && body.trim().is_empty()
        {
            continue;
        }
        output.push_str("<script");
        output.push_str(tag);
        output.push('>');
        if body.trim_start().starts_with("vpn_eval(") {
            output.push_str(unwrap_script(body).ok_or(Code::BAD_GATEWAY)?);
        } else {
            output.push_str(body);
        }
        output.push_str("</script>");
    }
    output.push_str(input);
    if output.contains("__vpn_host_crypt")
        || output.contains("__vpn_js_file")
        || output.contains("/wengine-vpn/js/main.js")
    {
        return Err(Code::BAD_GATEWAY);
    }
    Ok(output)
}

pub(super) fn service_host<'a>(url: &Url, hosts: &'a [(Endpoint, String)]) -> Option<&'a str> {
    let name = url.host_str()?;
    let port = url.port_or_known_default()?;
    hosts.iter().find_map(|(ep, host)| {
        let is_service = host == name && url.port().is_none();
        let is_endpoint = ep.addr.ip().to_string() == name
            && ep.addr.port() == port
            && ep.https == (url.scheme() == "https");
        ((is_service || is_endpoint)
            && host.ends_with(".hub.xjtu.cn")
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.')))
        .then_some(host.as_str())
    })
}

// 只替换可识别的服务地址，保留原字节中的路径、查询、转义和未知站外地址。
fn links(input: &str, hosts: &[(Endpoint, String)]) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((before, after)) = rest.split_once("http") {
        output.push_str(before);
        let source = &rest[before.len()..];
        let mut used = 4;
        let mut rewritten = false;
        if after.starts_with("://") || after.starts_with("s://") {
            let end = source
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '"' | '\'' | '<' | '>' | '?' | '#' | '`' | ')' | '(')
                })
                .unwrap_or(source.len());
            let part = &source[..end];
            let limit = if let Some(path) = part.strip_prefix("https://webvpn.xjtu.edu.cn/") {
                path.split_once('/')
                    .map(|(_, h)| part.len() - h.len() + h.find('/').unwrap_or(h.len()))
            } else {
                part.split_once("://")
                    .map(|(_, h)| part.len() - h.len() + h.find('/').unwrap_or(h.len()))
            };
            if let Some(n) = limit.filter(|&n| n <= 768)
                && let Ok(wire) = Url::parse(&part[..n])
                && wire.username().is_empty()
                && wire.password().is_none()
                && let Ok(decoded) = xjtu_login_core::logical_url(&wire)
                && let Some(host) = service_host(&decoded, hosts)
            {
                output.push_str("https://");
                output.push_str(host);
                used = n;
                rewritten = true;
            }
        }
        if !rewritten {
            output.push_str("http");
        }
        rest = &source[used..];
    }
    output.push_str(rest);
    output
}

pub(super) fn restore(html: &str, hosts: &[(Endpoint, String)]) -> Result<String, Code> {
    Ok(links(&scripts(html)?, hosts))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_only_known_wrappers() {
        let source = r#"<script>var __vpn_js_file="";var __vpn_host_crypt="";</script><script src="/wengine-vpn/js/main.js?ver=1" charset="utf-8"></script><script>vpn_eval((function(){fetch('/api');}
).toString().slice(11, -1),"");</script><script>hello()</script>"#;
        assert_eq!(
            restore(source, &[]).unwrap(),
            "<script>fetch('/api');</script><script>hello()</script>"
        );
        assert_eq!(
            unwrap_script(
                "vpn_eval((function(){fetch('/test');}\n).toString().slice(12, -2),\"\");"
            ),
            Some("fetch('/test');")
        );
        assert!(restore("<script>vpn_eval(bad)</script>", &[]).is_err());
    }

    #[test]
    fn known_hosts_only() {
        let ep = Endpoint {
            addr: "10.1.1.1:8080".parse().unwrap(),
            https: false,
        };
        let sample =
            "http://10.1.1.1:8080/path?q=1&amp;a=2 http://chat.hub.xjtu.cn/ https://example.org";
        assert_eq!(
            restore(sample, &[(ep, "chat.hub.xjtu.cn".into())]).unwrap(),
            "https://chat.hub.xjtu.cn/path?q=1&amp;a=2 https://chat.hub.xjtu.cn/ https://example.org"
        );
    }
}
