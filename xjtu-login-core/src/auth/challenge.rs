//! 一次 CAS 流程里的交互由应用决定。不得记录手机提示、身份列表或验证码。
use super::*;
use reqwest::{Client, RequestBuilder};
use serde_json::json;
use std::pin::Pin;
use zeroize::Zeroizing;

/// 交互处理器收到的数据仅用于当前认证，不应缓存。
pub enum Challenge {
    ConfirmSms { phone_hint: Option<String> },
    SmsCode,
    Captcha(Vec<u8>),
    ChooseIdentity(Vec<String>),
}

pub enum Answer {
    SendSms,
    Code(String),
    Identity(usize),
    Cancel,
}

pub(crate) type Handler =
    Box<dyn Fn(Challenge) -> Pin<Box<dyn Future<Output = Answer> + Send>> + Send + Sync>;

async fn api(request: RequestBuilder) -> Result<Value> {
    let stage = "短信验证";
    let bytes = body(send(request, stage).await?, stage, 64 * 1024).await?;
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidJson)?;
    if value["code"] != 0 {
        return Err(Error::Rejected);
    }
    Ok(value["data"].take())
}

pub(super) async fn sms(
    ctx: &AccountContext,
    client: &Client,
    mode: AccessMode,
    flow: &str,
    state: &str,
) -> Result<()> {
    let handler = ctx.handler().ok_or(Error::MfaRequired)?;
    let endpoint = |path: &str| {
        address(
            mode,
            &Url::parse(&format!("{CAS}{path}")).map_err(|_| Error::InvalidRequest)?,
        )
    };
    let init = endpoint(&format!("/cas/{flow}/initByType/securephone"))?;
    let info = api(client.get(init).query(&[("state", state)])).await?;
    let gid = info["gid"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(Error::MfaRequired)?;
    let phone_hint = info["securePhone"].as_str().map(str::to_owned);
    if !matches!(
        handler(Challenge::ConfirmSms { phone_hint }).await,
        Answer::SendSms
    ) {
        return Err(Error::MfaRequired);
    }
    api(client
        .post(endpoint("/attest/api/guard/securephone/send")?)
        .json(&json!({"gid":gid})))
    .await?;
    let Answer::Code(code) = handler(Challenge::SmsCode).await else {
        return Err(Error::MfaRequired);
    };
    let code = Zeroizing::new(code);
    if code.is_empty() || code.len() > 16 || !code.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Rejected);
    }
    let result = api(client
        .post(endpoint("/attest/api/guard/securephone/valid")?)
        .json(&json!({"gid":gid,"code":code.as_str()})))
    .await?;
    if result.get("status").is_some_and(|v| v != 2 && v != "2") {
        return Err(Error::Rejected);
    }
    Ok(())
}

pub(super) async fn captcha(
    ctx: &AccountContext,
    client: &Client,
    mode: AccessMode,
) -> Result<String> {
    let handler = ctx.handler().ok_or(Error::CaptchaRequired)?;
    let url = address(
        mode,
        &Url::parse(&format!("{CAS}/cas/captcha.jpg")).unwrap(),
    )?;
    let response = send(client.get(url), "图形验证码").await?;
    let image = body(response, "图形验证码", 512 * 1024).await?;
    match handler(Challenge::Captcha(image)).await {
        Answer::Code(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(Error::CaptchaRequired),
    }
}
