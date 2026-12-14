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

    let mut has_cookie_header = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("cookie") {
            has_cookie_header = true;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    if !has_cookie_header && let Some(cookie) = webvpn_cookie {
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

    Ok(CharonResponse {
        status,
        headers,
        body,
        channel: RouteChannel::WebVpn,
        target_url: vpn_url.to_string(),
        node_id,
    })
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
}
