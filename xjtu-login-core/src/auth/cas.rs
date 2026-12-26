use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::{Client, Response, StatusCode};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey};
use scraper::{Html, Selector};
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use super::site::SsoSite;
use crate::{
    AccessMode, AccountContext,
    endpoints::{CAS, WEBVPN as PORTAL},
    http::{Error, Result, body, location, origin_is, send},
    webvpn::{address, decode},
};
use Error::{CaptchaRequired, IdentityRequired, MfaRequired, Rejected, Unexpected};

struct Form {
    captcha: bool,
    execution: String,
    mfa_enabled: bool,
}

fn parse_form(html: &str) -> Result<Form> {
    let page = Html::parse_document(html);
    let attr = |css| Selector::parse(css).expect("内置 CAS 选择器无效");
    let captcha = page
        .select(&attr("img[src*=captcha], img[src*=kaptcha]"))
        .next()
        .is_some();
    // 当前 CAS 页面包含多个表单，fm1 是密码表单。
    let execution = page
        .select(&attr("form#fm1 input[name=execution]"))
        .next()
        .and_then(|el| el.value().attr("value"))
        .filter(|s| !s.is_empty())
        .ok_or(Unexpected("未识别 CAS 密码登录表单"))?;
    // 只解析配置中的 JSON 字符串，不执行页面脚本。
    let config =
        Regex::new(r#"globalConfig\s*=\s*eval\('\('\s*\+\s*("(?:\\.|[^"\\])*")\s*\+\s*'\)'\s*\)"#)
            .unwrap()
            .captures(html)
            .and_then(|m| serde_json::from_str::<String>(&m[1]).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .ok_or(Unexpected("无法识别 CAS 认证配置"))?;
    let mfa_enabled = match &config["mfaEnabled"] {
        Value::Bool(enabled) => *enabled,
        Value::String(s) if s == "true" || s == "false" => s == "true",
        _ => return Err(Unexpected("无法确认 CAS 二次验证配置")),
    };
    Ok(Form {
        captcha,
        execution: execution.to_owned(),
        mfa_enabled,
    })
}

pub(super) fn login_url() -> Url {
    let mut url = Url::parse(CAS).unwrap().join("/cas/login").unwrap();
    url.query_pairs_mut()
        .append_pair("service", &format!("{PORTAL}/login?cas_login=true"));
    url
}

async fn public_key(client: &Client, mode: AccessMode) -> Result<RsaPublicKey> {
    let stage = "获取 CAS 公钥";
    let resp = send(
        client.get(address(
            mode,
            &Url::parse(&format!("{CAS}/cas/jwt/publicKey")).unwrap(),
        )?),
        stage,
    )
    .await?;
    let data = body(resp, stage, 32 * 1024).await?;
    parse_key(&data)
}

fn parse_key(data: &[u8]) -> Result<RsaPublicKey> {
    // CAS 把整段 Base64 放在一行，严格按 64 列解析 PEM 会失败。
    let invalid = || Unexpected("CAS 公钥格式无效");
    let pem = std::str::from_utf8(data).map_err(|_| invalid())?.trim();
    let body = pem
        .strip_prefix("-----BEGIN PUBLIC KEY-----")
        .and_then(|s| s.strip_suffix("-----END PUBLIC KEY-----"))
        .ok_or_else(invalid)?;
    let der = STANDARD
        .decode(body.split_whitespace().collect::<String>())
        .map_err(|_| invalid())?;
    RsaPublicKey::from_public_key_der(&der).map_err(|_| invalid())
}

enum Next {
    Password,
    Security(String, String),
    Identity(String, Vec<(String, String)>),
}

fn next_step(text: &str) -> Result<Next> {
    let page = Html::parse_document(text);
    let input = |name: &str| {
        page.select(&Selector::parse(&format!("input[name={name}]")).unwrap())
            .next()
            .and_then(|e| e.value().attr("value"))
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    if let Some(state) = input("secState") {
        return Ok(Next::Security(
            input("execution").ok_or(MfaRequired)?,
            state,
        ));
    }
    let choices = page
        .select(&Selector::parse(".account-wrap").unwrap())
        .filter_map(|e| {
            let name = e
                .select(&Selector::parse(".name").unwrap())
                .next()?
                .text()
                .collect::<String>();
            let label = e
                .select(&Selector::parse("el-radio[label]").unwrap())
                .next()?
                .value()
                .attr("label")?;
            Some((name, label.to_owned()))
        })
        .collect::<Vec<_>>();
    if !choices.is_empty() {
        return Ok(Next::Identity(
            input("execution").ok_or(IdentityRequired)?,
            choices,
        ));
    }
    Ok(Next::Password)
}

fn mfa_state(json: &Value) -> Result<(bool, &str)> {
    if json
        .get("code")
        .is_some_and(|code| code != 0 && code != "0")
    {
        return Err(Rejected);
    }
    let data = json.get("data").filter(|v| v.is_object()).unwrap_or(json);
    match data["need"].as_bool() {
        Some(need) => data["state"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(|s| (need, s))
            .ok_or(Unexpected("缺少 CAS 验证状态")),
        None => Err(Unexpected("无法确认 CAS 二次验证要求")),
    }
}

async fn encrypt_password(
    client: &Client,
    mode: AccessMode,
    ctx: &AccountContext,
) -> Result<Zeroizing<String>> {
    let key = public_key(client, mode).await?;
    let password = ctx.password()?;
    let encrypted = key
        .encrypt(&mut rand::rngs::OsRng, Pkcs1v15Encrypt, password.as_bytes())
        .map_err(|_| Unexpected("CAS 密码加密失败"))?;
    Ok(Zeroizing::new(format!(
        "__RSA__{}",
        STANDARD.encode(encrypted)
    )))
}

async fn check_mfa(
    client: &Client,
    mode: AccessMode,
    url: &Url,
    ctx: &AccountContext,
    password: &str,
    device_id: &str,
) -> Result<String> {
    let request = client
        .post(address(
            mode,
            &Url::parse(&format!("{CAS}/cas/mfa/detect")).unwrap(),
        )?)
        .header("referer", url.as_str())
        .form(&[
            ("username", ctx.username()),
            ("password", password),
            ("fpVisitorId", device_id),
            ("loginType", "passwordLogin"),
        ]);
    let stage = "CAS 二次验证检查";
    let data = body(send(request, stage).await?, stage, 32 * 1024).await?;
    let json: Value =
        serde_json::from_slice(&data).map_err(|_| Unexpected("CAS 二次验证响应不是 JSON"))?;
    let (needed, state) = mfa_state(&json)?;
    if needed {
        super::challenge::sms(ctx, client, mode, "mfa", state).await?;
    }
    Ok(state.to_owned())
}

async fn submit(
    client: &Client,
    ctx: &AccountContext,
    mode: AccessMode,
    url: Url,
    text: &str,
    before_submission: bool,
) -> Result<Response> {
    let form = parse_form(text)?;
    let captcha = if form.captcha {
        super::challenge::captcha(ctx, client, mode).await?
    } else {
        String::new()
    };
    // 图形验证码等交互开始后，保留原始错误阶段。
    let password = encrypt_password(client, mode, ctx).await.map_err(|error| {
        if before_submission && !form.captcha {
            preflight_error(error)
        } else {
            error
        }
    })?;
    let device_id = ctx.visitor_id();
    let state = if form.mfa_enabled {
        check_mfa(client, mode, &url, ctx, &password, device_id).await?
    } else {
        String::new()
    };
    let request = client
        .post(url.clone())
        .header("referer", url.as_str())
        .form(&[
            ("username", ctx.username()),
            ("password", password.as_str()),
            ("execution", &form.execution),
            ("_eventId", "submit"),
            ("submit1", "Login1"),
            ("fpVisitorId", device_id),
            ("currentMenu", "1"),
            ("failN", "0"),
            ("captcha", &captcha),
            ("mfaState", &state),
            ("geolocation", ""),
            ("trustAgent", ""),
        ]);

    send(request, "提交 CAS 密码表单").await
}

fn trusted(url: &Url, entry: &Url) -> bool {
    origin_is(url, CAS)
        || origin_is(url, &entry.origin().ascii_serialization())
        || origin_is(url, "https://identity1.xjtu.edu.cn")
        || origin_is(url, "https://cas.xjtu.edu.cn")
        || origin_is(url, "https://org.xjtu.edu.cn")
}

// 区分提交前网络错误与 HTTP 拒绝，仅用于诊断，不影响通道选择。
fn preflight_error(error: Error) -> Error {
    match error {
        Error::Network(_) => Error::ProbeUnavailable,
        other => other,
    }
}

/// 唯一允许提交密码的入口是校方 CAS；所有回调均重新构造 GET。
pub(super) async fn login(
    client: &Client,
    ctx: &AccountContext,
    mode: AccessMode,
    entry: Url,
) -> Result<()> {
    flow(client, ctx, mode, entry, None).await.map(|_| ())
}

pub(super) async fn flow(
    client: &Client,
    ctx: &AccountContext,
    mode: AccessMode,
    entry: Url,
    site: Option<SsoSite>,
) -> Result<Option<Url>> {
    match follow(
        client,
        client,
        ctx,
        &mut crate::routing::Choice::fixed(mode),
        entry,
        site,
        |_| Ok(()),
    )
    .await?
    {
        Landing::Page(_url) => Ok(None),
        Landing::Grant(url) => Ok(Some(url)),
    }
}

pub(crate) enum Landing {
    Page(Url),
    Grant(Url),
}

/// 站点可以收紧跳转范围或升级协议。所有改写后的地址仍须通过统一校验。
pub(crate) async fn follow(
    entry_client: &Client,
    client: &Client,
    ctx: &AccountContext,
    choice: &mut crate::routing::Choice,
    entry: Url,
    site: Option<SsoSite>,
    mut redirect: impl FnMut(&mut Url) -> Result<()>,
) -> Result<Landing> {
    let mode = choice.mode;
    let allowed = |url: &Url| {
        #[cfg(feature = "service")]
        if mode == AccessMode::WebVpn && crate::service::venue_redirect(mode, &entry, url) {
            return true;
        }
        #[cfg(feature = "service")]
        if mode == AccessMode::Direct && crate::service::gmis_redirect(&entry, url) {
            return true;
        }
        trusted(url, &entry)
            || site.is_some_and(|s| {
                s.accepts(url)
                    && (s != SsoSite::JwApp || url.path().starts_with("/app/") || s.complete(url))
            })
    };
    let mut oauth_retry = matches!(site, Some(SsoSite::Hello | SsoSite::JwApp));
    let mut seen = std::collections::HashSet::new();
    let portal = origin_is(&entry, PORTAL);
    let first = if portal { login_url() } else { entry.clone() };
    let initial = entry_client.get(address(mode, &first)?);
    let mut response = choice
        .send(initial, crate::RouteTarget::safe_entry(&first))
        .await
        .map_err(|_| Error::ProbeUnavailable)?;
    let mut submitted = false;
    let mut security = false;
    let mut identity = false;
    for _ in 0..16 {
        let before_submission = !submitted && !identity && !security;
        let read_error = |error| {
            if before_submission {
                preflight_error(error)
            } else {
                error
            }
        };
        let current = decode(response.url())?;
        if response.status() == StatusCode::OK {
            if origin_is(&current, CAS) && current.path() == "/cas/login" {
                let url = response.url().clone();
                let bytes = body(response, "CAS 页面", 1024 * 1024)
                    .await
                    .map_err(read_error)?;
                let text = String::from_utf8_lossy(&bytes);
                match next_step(&text)? {
                    Next::Security(execution, state) => {
                        if security {
                            return Err(MfaRequired);
                        }
                        security = true;
                        super::challenge::sms(ctx, client, mode, "sec", &state).await?;
                        response = send(
                            client.post(url).form(&[
                                ("secState", state.as_str()),
                                ("execution", &execution),
                                ("_eventId", "submit"),
                                ("submit", "Login1"),
                                ("geolocation", ""),
                                ("fpVisitorId", ctx.visitor_id()),
                            ]),
                            "提交二次验证",
                        )
                        .await?;
                        continue;
                    }
                    Next::Identity(execution, choices) => {
                        if identity {
                            return Err(IdentityRequired);
                        }
                        identity = true;
                        let handler = ctx.handler().ok_or(IdentityRequired)?;
                        let event = crate::Challenge::ChooseIdentity(
                            choices.iter().map(|(name, _)| name.clone()).collect(),
                        );
                        let crate::Answer::Identity(index) = handler(event).await else {
                            return Err(IdentityRequired);
                        };
                        let (_, label) = choices.get(index).ok_or(IdentityRequired)?;
                        response = send(
                            client.post(url).form(&[
                                ("execution", execution.as_str()),
                                ("_eventId", "submit"),
                                ("geolocation", ""),
                                ("fpVisitorId", ctx.visitor_id()),
                                ("trustAgent", ""),
                                ("username", label),
                                ("useDefault", "false"),
                            ]),
                            "提交身份选择",
                        )
                        .await?;
                        continue;
                    }
                    Next::Password if submitted => {
                        return Err(if text.contains("captcha.jpg") {
                            CaptchaRequired
                        } else {
                            Rejected
                        });
                    }
                    Next::Password => {}
                }
                let callback = current
                    .query_pairs()
                    .find(|(k, _)| k == "service")
                    .and_then(|(_, v)| Url::parse(&v).ok())
                    .ok_or(Unexpected("CAS 缺少回调"))?;
                if !allowed(&decode(&callback)?) {
                    return Err(Unexpected("未授权的 CAS 回调"));
                }
                response = submit(client, ctx, mode, url, &text, before_submission).await?;
                submitted = true;
                continue;
            }
            if oauth_retry && origin_is(&current, "https://org.xjtu.edu.cn") {
                oauth_retry = false;
                response = send(client.get(address(mode, &entry)?), "重新读取授权入口")
                    .await
                    .map_err(read_error)?;
                continue;
            }
            return Ok(Landing::Page(current));
        }
        if !matches!(response.status().as_u16(), 301..=303 | 307 | 308) {
            return Err(Error::Http("认证跳转", response.status()));
        }
        if !before_submission && matches!(response.status().as_u16(), 307 | 308) {
            return Err(Unexpected("禁止重放认证表单"));
        }
        let mut next = decode(&location(&response)?)?;
        if site == Some(SsoSite::Hello)
            && origin_is(&next, "http://hello.xjtu.edu.cn")
            && next.path() == "/yingxin/login/xjtu/oauth/pc"
        {
            next.set_scheme("https")
                .map_err(|_| Error::UnsupportedRoute)?;
        }
        if site == Some(SsoSite::JwApp)
            && (origin_is(&next, "http://jwapp.xjtu.edu.cn")
                || origin_is(&next, "http://org.xjtu.edu.cn"))
        {
            next.set_scheme("https")
                .map_err(|_| Error::UnsupportedRoute)?;
        }
        redirect(&mut next)?;
        if !allowed(&next) {
            return Err(Unexpected("未授权的认证跳转"));
        }
        if site.is_some_and(|s| s.complete(&next)) {
            return Ok(Landing::Grant(next));
        }
        if matches!(site, Some(SsoSite::Hello | SsoSite::JwApp))
            && site.is_some_and(|s| s.accepts(&next))
            && !seen.insert(next.clone())
        {
            return Err(Unexpected("业务回调重复跳转"));
        }
        response = send(client.get(address(mode, &next)?), "认证跳转")
            .await
            .map_err(read_error)?;
    }
    Err(Unexpected("认证跳转次数过多"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_password_form_can_supply_execution() {
        let page = r#"
            <form id="other"><input name="execution" value="other"></form>
            <form id="fm1"><input name="execution" value="password"></form>
            <script>globalConfig = eval('(' + "{\"mfaEnabled\":true}" + ')')</script>
        "#;
        let form = parse_form(page).unwrap();
        assert_eq!(form.execution, "password");
        assert!(form.mfa_enabled);
        assert!(parse_form(&page.replace("fm1", "unknown")).is_err());
    }

    #[tokio::test]
    async fn preflight_disconnect_differs_from_http_denial() {
        use axum::{Router, routing::get};
        use tokio::net::TcpListener;
        let ctx = AccountContext::builder(crate::Account::new("student", "test".into()).unwrap())
            .visitor_id("example")
            .build()
            .unwrap();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        for target in [None, Some(SsoSite::Card)] {
            for denied in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let entry =
                    Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
                let server = tokio::spawn(async move {
                    if denied {
                        let app = Router::new().route("/", get(|| async { StatusCode::FORBIDDEN }));
                        axum::serve(listener, app).await.unwrap()
                    } else {
                        drop(listener.accept().await.unwrap());
                    }
                });
                let error = flow(&client, &ctx, AccessMode::Direct, entry, target)
                    .await
                    .unwrap_err();
                server.abort();
                if denied {
                    assert!(matches!(error, Error::Http(_, StatusCode::FORBIDDEN)))
                } else {
                    assert!(matches!(error, Error::ProbeUnavailable))
                }
            }
        }
    }

    #[test]
    fn interactive_steps_do_not_fall_back_to_a_second_password_submit() {
        let page =
            r#"<input name="execution" value="example"><input name="secState" value="a&amp;b">"#;
        assert!(matches!(next_step(page),Ok(Next::Security(_,state)) if state=="a&b"));
        let identities = r#"<input name="execution" value="test"><div class="account-wrap"><div class="name">Student</div><el-radio label="choice"></el-radio></div>"#;
        assert!(matches!(next_step(identities),Ok(Next::Identity(_,options)) if options.len()==1));
        assert!(matches!(
            mfa_state(&serde_json::json!({"code":0,"data":{"need":true,"state":"synthetic"}})),
            Ok((true, _))
        ));
        assert!(
            mfa_state(&serde_json::json!({"code":1,"data":{"need":false,"state":"example"}}))
                .is_err()
        );
    }
}
