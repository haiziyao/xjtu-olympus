use std::time::Duration;

use aes::cipher::{AsyncStreamCipher, KeyIvInit};
use reqwest::Client;
use url::Url;

use crate::error::CharonError;
use crate::transport::{CharonRequest, CharonResponse, RouteChannel};

/// 西交 WebVPN (WRDVPN) 固定 AES-128-CFB 密钥与 IV
pub const WEBVPN_KEY: &[u8; 16] = b"wrdvpnisthebest!";

/// 将校内 HTTP/HTTPS 目标地址编码为交大 WebVPN 代理地址
///
/// 例如：
/// - `http://10.69.254.9:8080/health` -> `https://webvpn.xjtu.edu.cn/http-8080/77726476...<hex>/health`
/// - `https://lms.xjtu.edu.cn/api/profile` -> `https://webvpn.xjtu.edu.cn/https/77726476...<hex>/api/profile`
pub fn encode_webvpn_url(target: &Url, webvpn_origin: &str) -> Result<Url, CharonError> {
    if !target.username().is_empty() || target.password().is_some() {
        return Err(CharonError::UnsupportedWebVpnUrl(
            "不支持包含用户凭据的 URL".into(),
        ));
    }

    let origin = webvpn_origin.trim_end_matches('/');
    if target.origin().ascii_serialization() == origin {
        return Ok(target.clone());
    }

    let segment = match target.scheme() {
        "https" => match target.port() {
            Some(port) if port != 443 => format!("https-{port}"),
            _ => "https".to_string(),
        },
        "http" => {
            let port = target
                .port_or_known_default()
                .ok_or_else(|| CharonError::UnsupportedWebVpnUrl(target.to_string()))?;
            format!("http-{port}")
        }
        other => {
            return Err(CharonError::UnsupportedWebVpnUrl(format!(
                "WebVPN 仅支持 http/https，收到 {other}"
            )));
        }
    };

    let mut host_bytes = target
        .host_str()
        .ok_or_else(|| CharonError::InvalidUrl(target.to_string()))?
        .as_bytes()
        .to_vec();

    cfb_mode::Encryptor::<aes::Aes128>::new(WEBVPN_KEY.into(), WEBVPN_KEY.into())
        .encrypt(&mut host_bytes);

    let mut vpn = Url::parse(&format!(
        "{origin}/{segment}/{}{}{}",
        hex::encode(WEBVPN_KEY),
        hex::encode(host_bytes),
        target.path()
    ))
    .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;

    vpn.set_query(target.query());
    vpn.set_fragment(target.fragment());
    Ok(vpn)
}

/// 将交大 WebVPN 代理地址还原为原始校内 HTTP/HTTPS 地址
pub fn decode_webvpn_url(vpn_url: &Url, webvpn_origin: &str) -> Result<Url, CharonError> {
    let origin = webvpn_origin.trim_end_matches('/');
    if vpn_url.origin().ascii_serialization() != origin {
        return Ok(vpn_url.clone());
    }

    let Some((segment, rest)) = vpn_url.path().trim_start_matches('/').split_once('/') else {
        return Ok(vpn_url.clone());
    };

    let (scheme, port) = match segment {
        "https" | "http" => (segment, None),
        _ => {
            if let Some(p) = segment.strip_prefix("http-") {
                (
                    "http",
                    Some(
                        p.parse::<u16>()
                            .map_err(|_| CharonError::UnsupportedWebVpnUrl(segment.into()))?,
                    ),
                )
            } else if let Some(p) = segment.strip_prefix("https-") {
                (
                    "https",
                    Some(
                        p.parse::<u16>()
                            .map_err(|_| CharonError::UnsupportedWebVpnUrl(segment.into()))?,
                    ),
                )
            } else {
                return Ok(vpn_url.clone());
            }
        }
    };

    let (encoded, path) = rest.split_once('/').unwrap_or((rest, ""));
    let key_hex = hex::encode(WEBVPN_KEY);
    let cipher_hex = encoded
        .strip_prefix(&key_hex)
        .ok_or_else(|| CharonError::UnsupportedWebVpnUrl("WebVPN 主机前缀不匹配".into()))?;

    let mut host_bytes = hex::decode(cipher_hex)
        .map_err(|e| CharonError::UnsupportedWebVpnUrl(format!("无效的十六进制密文: {e}")))?;
    cfb_mode::Decryptor::<aes::Aes128>::new(WEBVPN_KEY.into(), WEBVPN_KEY.into())
        .decrypt(&mut host_bytes);

    let host = std::str::from_utf8(&host_bytes)
        .map_err(|_| CharonError::UnsupportedWebVpnUrl("解密后的主机名不是合法 UTF-8".into()))?;

    let mut logical = Url::parse(&format!("{scheme}://{host}/{path}"))
        .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
    if let Some(p) = port {
        let _ = logical.set_port(Some(p));
    }
    logical.set_query(vpn_url.query());
    logical.set_fragment(vpn_url.fragment());
    Ok(logical)
}

/// 经由交大 WebVPN 执行一次 HTTP/HTTPS 请求
pub async fn send_via_webvpn(
    client: &Client,
    webvpn_origin: &str,
    webvpn_cookie: Option<&str>,
    target_url: &str,
    req: &CharonRequest,
    timeout: Duration,
    node_id: Option<String>,
) -> Result<CharonResponse, CharonError> {
    let parsed = Url::parse(target_url).map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
    let vpn_url = encode_webvpn_url(&parsed, webvpn_origin)?;

    let mut builder = client
        .request(req.method.clone(), vpn_url.clone())
        .timeout(timeout);

    let mut browser_cookies: Vec<&str> = Vec::new();
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("accept-encoding") {
            // 避免浏览器请求 gzip/br 导致 WebVPN 返回压缩体而跳过 HTML/URL 反向清洗
            continue;
        }
        if k.eq_ignore_ascii_case("cookie") {
            if !v.trim().is_empty() {
                browser_cookies.push(v.trim());
            }
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    let merged_cookie = match (webvpn_cookie, browser_cookies.is_empty()) {
        (Some(vpn), true) => Some(vpn.to_string()),
        (Some(vpn), false) => Some(format!("{vpn}; {}", browser_cookies.join("; "))),
        (None, false) => Some(browser_cookies.join("; ")),
        (None, true) => None,
    };
    if let Some(cookie) = merged_cookie {
        builder = builder.header(reqwest::header::COOKIE, cookie);
    }
    if let Some(body) = &req.body {
        builder = builder.body(body.clone());
    }

    let resp = builder
        .send()
        .await
        .map_err(|e| CharonError::WebVpnFailed(format!("{vpn_url}: {e}")))?;

    if crate::auth::is_login_url(resp.url())
        || (resp.status().is_redirection()
            && resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|loc| loc.contains("/login")))
    {
        return Err(CharonError::WebVpnAuthRequired);
    }

    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_string(), val.to_string()))
        })
        .collect();
    let body = resp.bytes().await?.to_vec();

    let mut out = CharonResponse {
        status,
        headers,
        body,
        channel: RouteChannel::WebVpn,
        target_url: vpn_url.to_string(),
        node_id,
    };
    sanitize_webvpn_response(&mut out, webvpn_origin);
    Ok(out)
}

/// 反向清洗 WrdVPN 对响应头与网页正文的改写和脚本注入：
/// 1. 还原 `Location` 重定向头中的 WebVPN 编码 URL；
/// 2. 对 HTML 移除 WrdVPN 注入的 `__vpn_*` 配置块、`/wengine-vpn/js/main.js` 劫持脚本，并解包 `vpn_eval(...)`；
/// 3. 对 HTML/JS/CSS 把被 WrdVPN 改写的 `https://webvpn.xjtu.edu.cn/http[-port]/<hex>` 与相对 `/http[-port]/<hex>` 全部还原为原始 URL。
pub fn sanitize_webvpn_response(resp: &mut CharonResponse, webvpn_origin: &str) {
    let mut is_html = false;
    let mut is_text_web = false;

    for (k, v) in &mut resp.headers {
        if k.eq_ignore_ascii_case("location") {
            *v = restore_webvpn_urls_in_text(v, webvpn_origin);
        } else if k.eq_ignore_ascii_case("content-type") {
            let ct = v.to_ascii_lowercase();
            if ct.contains("text/html") || ct.contains("application/xhtml") {
                is_html = true;
                is_text_web = true;
            } else if ct.contains("javascript")
                || ct.contains("ecmascript")
                || ct.contains("text/css")
            {
                is_text_web = true;
            }
        }
    }

    if !is_text_web || resp.body.is_empty() {
        return;
    }

    let Ok(text) = std::str::from_utf8(&resp.body) else {
        return;
    };

    let mut cleaned = if is_html {
        let s = strip_wengine_injected_scripts(text);
        unwrap_vpn_eval_blocks(&s)
    } else {
        text.to_string()
    };
    cleaned = restore_webvpn_urls_in_text(&cleaned, webvpn_origin);
    resp.body = cleaned.into_bytes();
    resp.headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case("content-encoding"));
}

/// 移除 WrdVPN 注入到 `<head>` 的 `__vpn_hostname_data` 配置 `<script>` 与 `/wengine-vpn/js/main.js` 引用标签
fn strip_wengine_injected_scripts(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;

    while let Some(rel_start) = find_ascii_case_insensitive(&html[cursor..], "<script") {
        let start = cursor + rel_start;
        out.push_str(&html[cursor..start]);

        let Some(rel_end) = find_ascii_case_insensitive(&html[start..], "</script>") else {
            out.push_str(&html[start..]);
            return out;
        };
        let end = start + rel_end + "</script>".len();
        let block = &html[start..end];

        let is_vpn_config = block.contains("var __vpn_hostname_data")
            && block.contains("var __vpn_js_file");
        let is_vpn_loader = block.contains("/wengine-vpn/");
        if !is_vpn_config && !is_vpn_loader {
            out.push_str(block);
        }
        cursor = end;
    }

    out.push_str(&html[cursor..]);
    out
}

/// 解包 WrdVPN 对内联脚本加上的 `vpn_eval((function(){ ... }).toString().slice(12, -2),"");`
fn unwrap_vpn_eval_blocks(html: &str) -> String {
    const PREFIX: &str = "vpn_eval((function(){";
    const SUFFIX_ANCHOR: &str = ").toString().slice(12, -2)";

    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;

    while let Some(rel_start) = html[cursor..].find(PREFIX) {
        let start = cursor + rel_start;
        let inner_start = start + PREFIX.len();

        let Some(rel_anchor) = html[inner_start..].find(SUFFIX_ANCHOR) else {
            out.push_str(&html[cursor..]);
            return out;
        };
        let anchor_pos = inner_start + rel_anchor;

        // 向前找到闭合 function(){ 的最后一个 `}`
        let inner_region = &html[inner_start..anchor_pos];
        let Some(brace_pos) = inner_region.rfind('}') else {
            out.push_str(&html[cursor..anchor_pos + SUFFIX_ANCHOR.len()]);
            cursor = anchor_pos + SUFFIX_ANCHOR.len();
            continue;
        };

        // 向后吞掉 `,"");` 或 `);`
        let after_anchor = anchor_pos + SUFFIX_ANCHOR.len();
        let tail_end = if let Some(rel_close) = html[after_anchor..].find(')') {
            let mut end = after_anchor + rel_close + 1;
            if html[end..].starts_with(';') {
                end += 1;
            }
            end
        } else {
            after_anchor
        };

        out.push_str(&html[cursor..start]);
        out.push_str(&inner_region[..brace_pos]);
        cursor = tail_end;
    }

    out.push_str(&html[cursor..]);
    out
}

/// 将文本中的所有 WebVPN 加密 URL 前缀（绝对或相对路径）还原为原始 `http(s)://host[:port]`
pub fn restore_webvpn_urls_in_text(text: &str, webvpn_origin: &str) -> String {
    let key_hex = hex::encode(WEBVPN_KEY);
    if !text.contains(&key_hex) {
        return text.to_string();
    }
    let origin = webvpn_origin.trim_end_matches('/');

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while let Some(rel_key) = text[cursor..].find(&key_hex) {
        let key_pos = cursor + rel_key;
        let cipher_start = key_pos + key_hex.len();

        // 提取紧随其后的连续十六进制密文
        let cipher_len = text[cipher_start..]
            .bytes()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        let cipher_end = cipher_start + cipher_len;

        if cipher_len > 0
            && cipher_len % 2 == 0
            && let Some((match_start, scheme, port)) =
                match_webvpn_prefix(&text[cursor..key_pos], cursor, origin)
            && let Some(host) = decrypt_webvpn_host(&text[cipher_start..cipher_end])
        {
            out.push_str(&text[cursor..match_start]);
            match (scheme, port) {
                ("http", None | Some(80)) => {
                    out.push_str("http://");
                    out.push_str(&host);
                }
                ("https", None | Some(443)) => {
                    out.push_str("https://");
                    out.push_str(&host);
                }
                (s, Some(p)) => {
                    out.push_str(s);
                    out.push_str("://");
                    out.push_str(&host);
                    out.push(':');
                    out.push_str(&p.to_string());
                }
                (s, None) => {
                    out.push_str(s);
                    out.push_str("://");
                    out.push_str(&host);
                }
            }
            cursor = cipher_end;
            continue;
        }

        // 未命中合法 WebVPN URL，保留并继续向后扫描
        out.push_str(&text[cursor..cipher_start]);
        cursor = cipher_start;
    }

    out.push_str(&text[cursor..]);
    out
}

fn match_webvpn_prefix<'a>(
    before_key: &str,
    base_offset: usize,
    origin: &str,
) -> Option<(usize, &'a str, Option<u16>)> {
    let without_trailing_slash = before_key.strip_suffix('/')?;
    let slash_idx = without_trailing_slash.rfind('/')?;
    let segment = &without_trailing_slash[slash_idx + 1..];

    let (scheme, port): (&'a str, Option<u16>) = match segment {
        "http" => ("http", None),
        "https" => ("https", None),
        _ => {
            if let Some(p) = segment.strip_prefix("http-") {
                ("http", Some(p.parse::<u16>().ok()?))
            } else {
                let p = segment.strip_prefix("https-")?;
                ("https", Some(p.parse::<u16>().ok()?))
            }
        }
    };

    let before_segment_slash = &without_trailing_slash[..slash_idx];
    if let Some(stripped) = before_segment_slash.strip_suffix(origin) {
        return Some((base_offset + stripped.len(), scheme, port));
    }

    // 相对 WebVPN 路径（如 href="/http/777264..." 或 Location: /http/777264...）
    let prev_char = before_segment_slash.chars().next_back();
    let is_relative_boundary = matches!(
        prev_char,
        None | Some('"' | '\'' | '(' | '=' | ',' | ' ' | '\t' | '\r' | '\n')
    );
    if is_relative_boundary {
        return Some((base_offset + slash_idx, scheme, port));
    }

    None
}

fn decrypt_webvpn_host(cipher_hex: &str) -> Option<String> {
    let mut host_bytes = hex::decode(cipher_hex).ok()?;
    cfb_mode::Decryptor::<aes::Aes128>::new(WEBVPN_KEY.into(), WEBVPN_KEY.into())
        .decrypt(&mut host_bytes);
    let host = std::str::from_utf8(&host_bytes).ok()?;
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return None;
    }
    Some(host.to_string())
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_WEBVPN_ORIGIN;

    #[test]
    fn matches_xjtu_login_core_https_vector_and_round_trips() {
        let original = Url::parse("https://lms.xjtu.edu.cn/api/profile?term=1#profile").unwrap();
        let mapped = encode_webvpn_url(&original, DEFAULT_WEBVPN_ORIGIN).unwrap();
        assert_eq!(
            mapped.as_str(),
            "https://webvpn.xjtu.edu.cn/https/77726476706e69737468656265737421fcfa52d23f3a7c45300d8db9d6562d/api/profile?term=1#profile"
        );
        assert_eq!(
            decode_webvpn_url(&mapped, DEFAULT_WEBVPN_ORIGIN).unwrap(),
            original
        );
    }

    #[test]
    fn encodes_and_decodes_orangepi_http_port() {
        let original = Url::parse("http://10.69.254.9:8080/health").unwrap();
        let mapped = encode_webvpn_url(&original, DEFAULT_WEBVPN_ORIGIN).unwrap();
        assert!(mapped.path().starts_with("/http-8080/77726476706e69737468656265737421"));
        assert!(mapped.path().ends_with("/health"));
        assert_eq!(
            decode_webvpn_url(&mapped, DEFAULT_WEBVPN_ORIGIN).unwrap(),
            original
        );
    }

    #[test]
    fn sanitizes_wengine_injected_scripts_vpn_eval_and_rewritten_links() {
        let dirty_html = r#"<!DOCTYPE html>
<head>
<script>
var __vpn_hostname_data = "webvpn.xjtu.edu.cn";
var __vpn_js_file = "/wengine-vpn/js/main.js?ver=20211207";
</script>
<script src="/wengine-vpn/js/main.js?ver=20211207" charset="utf-8"></script>
</head>
<body>
<a href="https://webvpn.xjtu.edu.cn/http/77726476706e69737468656265737421f3ff408869387d52301083b88d1b203b">Chat</a>
<a href="/http/77726476706e69737468656265737421ffe744922b396e5530009caed64d292155d5105b/">OpenLife</a>
<a href="https://webvpn.xjtu.edu.cn/http/77726476706e69737468656265737421f3f84c91323e6144674588bc911b2b20cbe467195aee59bb30/health">API</a>
<script>vpn_eval((function(){
  fetch('/api/messages');
}
).toString().slice(12, -2),"");</script>
</body>"#;

        let mut resp = CharonResponse {
            status: 200,
            headers: vec![
                ("content-type".into(), "text/html; charset=utf-8".into()),
                (
                    "location".into(),
                    "https://webvpn.xjtu.edu.cn/http/77726476706e69737468656265737421f3ff408869387d52301083b88d1b203b/room"
                        .into(),
                ),
            ],
            body: dirty_html.as_bytes().to_vec(),
            channel: RouteChannel::WebVpn,
            target_url: "https://webvpn.xjtu.edu.cn/http-18081/test".into(),
            node_id: Some("orangepi-1".into()),
        };

        sanitize_webvpn_response(&mut resp, DEFAULT_WEBVPN_ORIGIN);

        let cleaned = String::from_utf8(resp.body).unwrap();
        assert!(!cleaned.contains("__vpn_hostname_data"));
        assert!(!cleaned.contains("/wengine-vpn/js/main.js"));
        assert!(!cleaned.contains("vpn_eval"));
        assert!(cleaned.contains("href=\"http://chat.hub.xjtu.cn\""));
        assert!(cleaned.contains("href=\"http://openlife.hub.xjtu.cn/\""));
        assert!(cleaned.contains("href=\"http://community-api.hub.xjtu.cn/health\""));
        assert!(cleaned.contains("fetch('/api/messages');"));
        assert_eq!(resp.headers[1].1, "http://chat.hub.xjtu.cn/room");
    }
}
