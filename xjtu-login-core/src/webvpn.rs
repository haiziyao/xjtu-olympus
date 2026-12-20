//! 与 Launcher 一致的 WebVPN 路由编码。仅用于已选定的网关通道。
use crate::{AccessMode, Error, Result, endpoints::WEBVPN, http::origin_is};
use aes::cipher::{AsyncStreamCipher, KeyIvInit};
use url::Url;

const WEBVPN_KEY: &[u8; 16] = b"wrdvpnisthebest!";

pub(crate) fn address(mode: AccessMode, url: &Url) -> Result<Url> {
    if mode == AccessMode::Direct {
        return Ok(url.clone());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::UnsupportedRoute);
    }
    if origin_is(url, WEBVPN) {
        return Ok(url.clone());
    }

    let segment = match url.scheme() {
        "https" => url
            .port()
            .map_or_else(|| "https".to_owned(), |port| format!("https-{port}")),
        "http" => format!(
            "http-{}",
            url.port_or_known_default().ok_or(Error::UnsupportedRoute)?
        ),
        _ => return Err(Error::UnsupportedRoute),
    };
    let mut host = url
        .host_str()
        .ok_or(Error::UnsupportedRoute)?
        .as_bytes()
        .to_vec();
    cfb_mode::Encryptor::<aes::Aes128>::new(WEBVPN_KEY.into(), WEBVPN_KEY.into())
        .encrypt(&mut host);
    let mut vpn = Url::parse(&format!(
        "{WEBVPN}/{segment}/{}{}{}",
        hex::encode(WEBVPN_KEY),
        hex::encode(host),
        url.path()
    ))
    .map_err(|_| Error::UnsupportedRoute)?;
    vpn.set_query(url.query());
    vpn.set_fragment(url.fragment());
    Ok(vpn)
}

pub(crate) fn decode(url: &Url) -> Result<Url> {
    if !origin_is(url, WEBVPN) {
        return Ok(url.clone());
    }
    let Some((segment, path)) = url.path().trim_start_matches('/').split_once('/') else {
        return Ok(url.clone());
    };
    let (scheme, port) = match segment {
        "https" | "http" => (segment, None),
        _ => match segment
            .strip_prefix("http-")
            .or_else(|| segment.strip_prefix("https-"))
        {
            Some(port) => (
                if segment.starts_with("https-") {
                    "https"
                } else {
                    "http"
                },
                Some(port.parse::<u16>().map_err(|_| Error::UnsupportedRoute)?),
            ),
            None => return Ok(url.clone()),
        },
    };
    let (encoded, path) = path.split_once('/').unwrap_or((path, ""));
    let suffix = encoded
        .strip_prefix(&hex::encode(WEBVPN_KEY))
        .ok_or(Error::UnsupportedRoute)?;
    let mut host = hex::decode(suffix).map_err(|_| Error::UnsupportedRoute)?;
    cfb_mode::Decryptor::<aes::Aes128>::new(WEBVPN_KEY.into(), WEBVPN_KEY.into())
        .decrypt(&mut host);
    let host = std::str::from_utf8(&host).map_err(|_| Error::UnsupportedRoute)?;
    let mut logical =
        Url::parse(&format!("{scheme}://{host}/{path}")).map_err(|_| Error::UnsupportedRoute)?;
    if logical.host_str() != Some(host) {
        return Err(Error::UnsupportedRoute);
    }
    if let Some(port) = port {
        logical
            .set_port(Some(port))
            .map_err(|_| Error::UnsupportedRoute)?;
    }
    if logical.host_str() == Some("webvpn.xjtu.edu.cn") {
        return Err(Error::UnsupportedRoute);
    }
    logical.set_query(url.query());
    logical.set_fragment(url.fragment());
    Ok(logical)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirects_preserve_scheme_port_path_and_query() {
        for input in [
            "https://lms.xjtu.edu.cn/api/profile",
            "https://example.test:9443/a%20b?u=a%26b",
            "http://10.0.0.1:8080/health",
            "http://example.test/",
        ] {
            let logical = Url::parse(input).unwrap();
            let wire = address(AccessMode::WebVpn, &logical).unwrap();
            assert_eq!(decode(&wire).unwrap(), logical);
        }
        let forged = Url::parse("https://webvpn.xjtu.edu.cn/https/invalid/login").unwrap();
        assert!(decode(&forged).is_err());
    }
}
