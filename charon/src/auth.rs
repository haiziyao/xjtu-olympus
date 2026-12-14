//! 西交统一身份认证（CAS）→ WebVPN 登录与会话校验。

use std::sync::LazyLock;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::{Client, StatusCode, header};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs1::DecodeRsaPublicKey, pkcs8::DecodePublicKey};
use serde_json::Value;
use url::Url;

use crate::error::CharonError;

pub const CAS_ORIGIN: &str = "https://login.xjtu.edu.cn";
const WEBVPN_USER_INFO_PATH: &str = "/user/info";

/// 校验当前 `reqwest::Client` 的 CookieJar 中是否持有有效的 WebVPN 会话，
/// 有效时返回登录用户名。
pub async fn verify_webvpn_session(
    client: &Client,
    webvpn_origin: &str,
) -> Result<String, CharonError> {
    let origin = webvpn_origin.trim_end_matches('/');
    let url = format!("{origin}{WEBVPN_USER_INFO_PATH}");
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| CharonError::WebVpnFailed(format!("校验 WebVPN 会话失败: {e}")))?;

    let final_url = resp.url().clone();
    if resp.status() == StatusCode::UNAUTHORIZED
        || resp.status().is_redirection()
        || is_login_url(&final_url)
    {
        return Err(CharonError::WebVpnAuthRequired);
    }
    if !resp.status().is_success() {
        return Err(CharonError::WebVpnAuthRequired);
    }

    let data: Value = resp
        .json()
        .await
        .map_err(|_| CharonError::WebVpnAuthRequired)?;
    let root = data.get("data").filter(|v| v.is_object()).unwrap_or(&data);
    root.get("username")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(CharonError::WebVpnAuthRequired)
}

/// 使用西交 NetID + 密码登录统一身份认证并换取 WebVPN 会话，成功返回用户名。
pub async fn login_webvpn(
    client: &Client,
    webvpn_origin: &str,
    username: &str,
    password: &str,
) -> Result<String, CharonError> {
    let username = username.trim();
    if username.is_empty() || password.is_empty() {
        return Err(CharonError::LoginFailed("账号和密码不能为空".into()));
    }
    if password.len() > 512 {
        return Err(CharonError::LoginFailed("密码长度无效".into()));
    }

    let origin = webvpn_origin.trim_end_matches('/');
    let service = format!("{origin}/login?cas_login=true");
    let mut login_url = Url::parse(&format!("{CAS_ORIGIN}/cas/login"))
        .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
    login_url
        .query_pairs_mut()
        .append_pair("service", &service);

    // 1. 拉取 CAS 登录页（若 CookieJar 已有有效 CAS TGT，可能直接重定向完成登录）
    let page_resp = client
        .get(login_url.clone())
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("访问 CAS 登录页失败: {e}")))?;

    let landed_url = page_resp.url().clone();
    if landed_url.origin().ascii_serialization() == origin && !is_login_url(&landed_url) {
        return verify_webvpn_session(client, origin).await;
    }

    let html = page_resp
        .text()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("读取 CAS 登录页失败: {e}")))?;
    let form = parse_cas_form(&html)?;

    // 2. 获取 CAS RSA 公钥并加密密码（__RSA__ + Base64(PKCS1v15)）
    let pubkey_resp = client
        .get(format!("{CAS_ORIGIN}/cas/jwt/publicKey"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("获取 CAS 公钥失败: {e}")))?;
    if !pubkey_resp.status().is_success() {
        return Err(CharonError::LoginFailed(format!(
            "获取 CAS 公钥返回 HTTP {}",
            pubkey_resp.status()
        )));
    }
    let pubkey_bytes = pubkey_resp
        .bytes()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("读取 CAS 公钥失败: {e}")))?;
    let encrypted_password = encrypt_cas_password(password, &pubkey_bytes)?;

    // 固定稳定的设备指纹 ID（32 位十六进制）
    let device_id = derive_device_id(username);

    // 3. 如启用了 MFA 探测，先请求 /cas/mfa/detect 获取 mfaState
    let mfa_state = if form.mfa {
        detect_mfa(
            client,
            &landed_url,
            username,
            &encrypted_password,
            &device_id,
        )
        .await?
    } else {
        String::new()
    };

    // 4. 提交 CAS 表单登录并跟随重定向至 WebVPN 回调页
    let post_resp = client
        .post(landed_url.clone())
        .header(header::REFERER, landed_url.as_str())
        .timeout(Duration::from_secs(15))
        .form(&[
            ("username", username),
            ("password", encrypted_password.as_str()),
            ("execution", form.execution.as_str()),
            ("_eventId", "submit"),
            ("submit1", "Login1"),
            ("fpVisitorId", device_id.as_str()),
            ("currentMenu", "1"),
            ("failN", "0"),
            ("captcha", ""),
            ("mfaState", mfa_state.as_str()),
            ("geolocation", ""),
            ("trustAgent", ""),
        ])
        .send()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("提交登录表单失败: {e}")))?;

    let final_url = post_resp.url().clone();
    if final_url.origin().ascii_serialization() == CAS_ORIGIN {
        let body = post_resp.text().await.unwrap_or_default();
        return Err(classify_cas_rejection(&body));
    }

    // 5. 最终通过 /user/info 校验 WebVPN 会话真实生效
    verify_webvpn_session(client, origin).await
}

pub(crate) fn is_login_url(url: &Url) -> bool {
    let path = url.path();
    url.origin().ascii_serialization() == CAS_ORIGIN
        || path == "/login"
        || path.starts_with("/login/")
        || path == "/cas/login"
}

struct CasForm {
    execution: String,
    mfa: bool,
}

fn parse_cas_form(html: &str) -> Result<CasForm, CharonError> {
    static EXEC_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"name\s*=\s*["']execution["'][^>]*value\s*=\s*["']([^"']+)["']"#).unwrap()
    });
    static EXEC_REV_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"value\s*=\s*["']([^"']+)["'][^>]*name\s*=\s*["']execution["']"#).unwrap()
    });
    static CONFIG_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"globalConfig\s*=\s*eval\('\('\s*\+\s*("(?:\\.|[^"\\])*")\s*\+\s*'\)'\s*\)"#)
            .unwrap()
    });

    let execution = EXEC_RE
        .captures(html)
        .or_else(|| EXEC_REV_RE.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| CharonError::LoginFailed("未找到 CAS 登录表单 execution 字段".into()))?;

    let config_json = CONFIG_RE
        .captures(html)
        .and_then(|c| serde_json::from_str::<String>(&c[1]).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let mfa = config_json
        .as_ref()
        .and_then(|v| v.get("mfaEnabled"))
        .is_none_or(|v| v != &Value::Bool(false) && v != "false");

    Ok(CasForm { execution, mfa })
}

fn classify_cas_rejection(html: &str) -> CharonError {
    if html.contains("account-wrap") {
        return CharonError::LoginFailed("该账号存在多身份需选择，暂不支持自动登录".into());
    }
    if html.contains("验证码") || html.contains("captcha") && html.contains("<img") {
        return CharonError::CaptchaRequired;
    }
    if html.contains("密码") {
        return CharonError::LoginFailed("校园账号或密码错误".into());
    }
    CharonError::LoginFailed("校园认证未通过，请检查账号密码或是否触发安全校验".into())
}

async fn detect_mfa(
    client: &Client,
    page_url: &Url,
    username: &str,
    encrypted_password: &str,
    device_id: &str,
) -> Result<String, CharonError> {
    let resp = client
        .post(format!("{CAS_ORIGIN}/cas/mfa/detect"))
        .header(header::REFERER, page_url.as_str())
        .timeout(Duration::from_secs(10))
        .form(&[
            ("username", username),
            ("password", encrypted_password),
            ("fpVisitorId", device_id),
            ("loginType", "passwordLogin"),
        ])
        .send()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("请求 MFA 检测失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(CharonError::LoginFailed(format!(
            "MFA 检测返回 HTTP {}",
            resp.status()
        )));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|_| CharonError::LoginFailed("无法解析 MFA 检测响应".into()))?;
    parse_mfa_state(&payload)
}

fn parse_mfa_state(payload: &Value) -> Result<String, CharonError> {
    let data = payload
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(payload);
    match data.get("need").and_then(Value::as_bool) {
        Some(false) => {}
        Some(true) => return Err(CharonError::MfaRequired),
        None => {
            return Err(CharonError::LoginFailed(
                "MFA 检测响应缺少 need 状态字段".into(),
            ));
        }
    }
    data.get("state")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| CharonError::LoginFailed("MFA 检测响应缺少 state 字段".into()))
}

fn encrypt_cas_password(password: &str, pem: &[u8]) -> Result<String, CharonError> {
    let invalid = || CharonError::LoginFailed("CAS 公钥格式无效".into());
    let pem_str = std::str::from_utf8(pem).map_err(|_| invalid())?.trim();

    let public = if let Some(body) = pem_str
        .strip_prefix("-----BEGIN PUBLIC KEY-----")
        .and_then(|s| s.strip_suffix("-----END PUBLIC KEY-----"))
    {
        let der = STANDARD
            .decode(body.split_whitespace().collect::<String>())
            .map_err(|_| invalid())?;
        RsaPublicKey::from_public_key_der(&der).map_err(|_| invalid())?
    } else if let Some(body) = pem_str
        .strip_prefix("-----BEGIN RSA PUBLIC KEY-----")
        .and_then(|s| s.strip_suffix("-----END RSA PUBLIC KEY-----"))
    {
        let der = STANDARD
            .decode(body.split_whitespace().collect::<String>())
            .map_err(|_| invalid())?;
        RsaPublicKey::from_pkcs1_der(&der).map_err(|_| invalid())?
    } else {
        let der = STANDARD
            .decode(pem_str.split_whitespace().collect::<String>())
            .map_err(|_| invalid())?;
        RsaPublicKey::from_public_key_der(&der)
            .or_else(|_| RsaPublicKey::from_pkcs1_der(&der))
            .map_err(|_| invalid())?
    };

    let encrypted = public
        .encrypt(&mut rand::rngs::OsRng, Pkcs1v15Encrypt, password.as_bytes())
        .map_err(|_| CharonError::LoginFailed("校园密码 RSA 加密失败".into()))?;

    Ok(format!("__RSA__{}", STANDARD.encode(encrypted)))
}

fn derive_device_id(username: &str) -> String {
    let mut hash: u128 = 0xcbf2_9ce4_8422_2325_1465_0fb0_739d_0383;
    for byte in username.as_bytes() {
        hash ^= *byte as u128;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:032x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{RsaPrivateKey, pkcs8::EncodePublicKey};

    #[test]
    fn parses_execution_and_mfa_flag() {
        let html = r#"<input type="hidden" name="execution" value="e1s1">
            <script>globalConfig = eval('(' + "{\"mfaEnabled\":false}" + ')')</script>"#;
        let form = parse_cas_form(html).unwrap();
        assert_eq!(form.execution, "e1s1");
        assert!(!form.mfa);
    }

    #[test]
    fn rsa_encrypt_produces_cas_prefix() {
        let priv_key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap();
        let pub_der = priv_key.to_public_key().to_public_key_der().unwrap();
        let encoded =
            encrypt_cas_password("secret-pass", STANDARD.encode(pub_der.as_bytes()).as_bytes())
                .unwrap();
        let cipher = STANDARD
            .decode(encoded.strip_prefix("__RSA__").unwrap())
            .unwrap();
        assert_eq!(
            priv_key.decrypt(Pkcs1v15Encrypt, &cipher).unwrap(),
            b"secret-pass"
        );
    }
}
