//! 西交统一身份认证（CAS）→ WebVPN 登录与会话校验（含图形验证码交互支持）。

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

/// CAS 触发图形验证码时携带的上下文，用于二次提交表单
#[derive(Debug, Clone)]
pub struct CaptchaChallenge {
    pub landed_url: String,
    pub execution: String,
    pub mfa_state: String,
    pub captcha_url: String,
    pub image_bytes: Vec<u8>,
    pub message: String,
}

/// 交互式登录结果（成功或需要输入图形验证码）
#[derive(Debug)]
pub enum LoginOutcome {
    Success { username: String },
    CaptchaRequired(CaptchaChallenge),
}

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

/// 非交互式登录封装（供 CLI/库直接调用）
pub async fn login_webvpn(
    client: &Client,
    webvpn_origin: &str,
    username: &str,
    password: &str,
) -> Result<String, CharonError> {
    match login_webvpn_interactive(client, webvpn_origin, username, password, None, "").await? {
        LoginOutcome::Success { username } => Ok(username),
        LoginOutcome::CaptchaRequired(_) => Err(CharonError::CaptchaRequired),
    }
}

/// 交互式登录：支持首轮直登以及 CAS 触发图形验证码后的二次带码提交
pub async fn login_webvpn_interactive(
    client: &Client,
    webvpn_origin: &str,
    username: &str,
    password: &str,
    challenge: Option<&CaptchaChallenge>,
    captcha_code: &str,
) -> Result<LoginOutcome, CharonError> {
    let username = username.trim();
    if username.is_empty() || password.is_empty() {
        return Err(CharonError::LoginFailed("账号和密码不能为空".into()));
    }
    if password.len() > 512 {
        return Err(CharonError::LoginFailed("密码长度无效".into()));
    }

    let origin = webvpn_origin.trim_end_matches('/');
    let device_id = derive_device_id(username);

    let (landed_url, execution, mfa_state, encrypted_password) = if let Some(ch) = challenge {
        let url = Url::parse(&ch.landed_url)
            .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
        let encrypted = fetch_and_encrypt_password(client, password).await?;
        let mfa = if ch.mfa_state.is_empty() {
            detect_mfa(client, &url, username, &encrypted, &device_id)
                .await
                .unwrap_or_default()
        } else {
            ch.mfa_state.clone()
        };
        (url, ch.execution.clone(), mfa, encrypted)
    } else {
        let service = format!("{origin}/login?cas_login=true");
        let mut login_url = Url::parse(&format!("{CAS_ORIGIN}/cas/login"))
            .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
        login_url
            .query_pairs_mut()
            .append_pair("service", &service);

        let page_resp = client
            .get(login_url.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| CharonError::LoginFailed(format!("访问 CAS 登录页失败: {e}")))?;

        let landed_url = page_resp.url().clone();
        if landed_url.origin().ascii_serialization() == origin && !is_login_url(&landed_url) {
            let user = verify_webvpn_session(client, origin).await?;
            return Ok(LoginOutcome::Success { username: user });
        }

        let html = page_resp
            .text()
            .await
            .map_err(|e| CharonError::LoginFailed(format!("读取 CAS 登录页失败: {e}")))?;
        let form = parse_cas_form(&html)?;

        let encrypted = fetch_and_encrypt_password(client, password).await?;
        let mfa_state = if form.mfa {
            detect_mfa(client, &landed_url, username, &encrypted, &device_id).await?
        } else {
            String::new()
        };

        // 如果登录页本身已要求验证码且本次尚未填写，先拉取验证码返回给界面
        if captcha_code.trim().is_empty() && page_requires_captcha(&html) {
            let captcha_url = extract_captcha_url(&html, &landed_url);
            let image_bytes = fetch_captcha_image(client, &captcha_url, &landed_url).await?;
            return Ok(LoginOutcome::CaptchaRequired(CaptchaChallenge {
                landed_url: landed_url.to_string(),
                execution: form.execution,
                mfa_state,
                captcha_url,
                image_bytes,
                message: "请输入图形验证码后继续登录".into(),
            }));
        }

        (landed_url, form.execution, mfa_state, encrypted)
    };

    let post_resp = client
        .post(landed_url.clone())
        .header(header::REFERER, landed_url.as_str())
        .timeout(Duration::from_secs(15))
        .form(&[
            ("username", username),
            ("password", encrypted_password.as_str()),
            ("execution", execution.as_str()),
            ("_eventId", "submit"),
            ("submit1", "Login1"),
            ("fpVisitorId", device_id.as_str()),
            ("currentMenu", "1"),
            ("failN", if challenge.is_some() { "1" } else { "0" }),
            ("captcha", captcha_code.trim()),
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
        let err = classify_cas_rejection(&body);
        if matches!(err, CharonError::CaptchaRequired) {
            let next_exec = parse_cas_form(&body)
                .map(|f| f.execution)
                .unwrap_or(execution);
            let captcha_url = extract_captcha_url(&body, &final_url);
            let image_bytes = fetch_captcha_image(client, &captcha_url, &final_url).await?;
            let msg = if challenge.is_some() {
                "验证码错误或已过期，请重新输入"
            } else {
                "交大认证触发安全校验，请输入图形验证码"
            };
            return Ok(LoginOutcome::CaptchaRequired(CaptchaChallenge {
                landed_url: final_url.to_string(),
                execution: next_exec,
                mfa_state,
                captcha_url,
                image_bytes,
                message: msg.into(),
            }));
        }
        return Err(err);
    }

    let user = verify_webvpn_session(client, origin).await?;
    Ok(LoginOutcome::Success { username: user })
}

/// 刷新当前验证码图片（保持同一 CookieJar 会话）
pub async fn refresh_captcha_image(
    client: &Client,
    challenge: &CaptchaChallenge,
) -> Result<Vec<u8>, CharonError> {
    let referer = Url::parse(&challenge.landed_url)
        .unwrap_or_else(|_| Url::parse(CAS_ORIGIN).unwrap());
    let mut url = Url::parse(&challenge.captcha_url)
        .unwrap_or_else(|_| Url::parse(&format!("{CAS_ORIGIN}/cas/captcha.jpg")).unwrap());
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    url.query_pairs_mut().append_pair("_t", &nonce.to_string());
    fetch_captcha_image(client, url.as_str(), &referer).await
}

async fn fetch_and_encrypt_password(client: &Client, password: &str) -> Result<String, CharonError> {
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
    encrypt_cas_password(password, &pubkey_bytes)
}

async fn fetch_captcha_image(
    client: &Client,
    captcha_url: &str,
    referer: &Url,
) -> Result<Vec<u8>, CharonError> {
    let resp = client
        .get(captcha_url)
        .header(header::REFERER, referer.as_str())
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("获取图形验证码失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(CharonError::LoginFailed(format!(
            "获取图形验证码返回 HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| CharonError::LoginFailed(format!("读取图形验证码失败: {e}")))?;
    Ok(bytes.to_vec())
}

fn page_requires_captcha(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("captcha.jpg") || lower.contains("kaptcha") || lower.contains("getcaptcha")
}

fn extract_captcha_url(html: &str, base_url: &Url) -> String {
    static IMG_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<img[^>]*src\s*=\s*["']([^"']*(?:captcha|kaptcha)[^"']*)["']"#).unwrap()
    });
    if let Some(cap) = IMG_RE.captures(html)
        && let Some(m) = cap.get(1)
        && let Ok(joined) = base_url.join(m.as_str())
    {
        return joined.to_string();
    }
    format!("{CAS_ORIGIN}/cas/captcha.jpg")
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
    if html.contains("验证码") || (html.to_ascii_lowercase().contains("captcha") && html.contains("<img")) {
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
    fn extracts_captcha_url_from_html() {
        let base = Url::parse("https://login.xjtu.edu.cn/cas/login").unwrap();
        let html = r#"<img id="captchaImg" src="/cas/captcha.jpg?r=123">"#;
        assert_eq!(
            extract_captcha_url(html, &base),
            "https://login.xjtu.edu.cn/cas/captcha.jpg?r=123"
        );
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
