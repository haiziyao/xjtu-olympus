use reqwest::{RequestBuilder, Response, StatusCode, header};
use thiserror::Error;
use url::Url;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Error)]
pub enum Error {
    #[error("无效的 HTTP 请求参数")]
    InvalidRequest,
    #[error("身份接口未返回完整的身份标识")]
    IdentityMissing,
    #[error("站点返回的身份与当前账号不一致")]
    IdentityMismatch,
    #[error("目标不支持此访问通道")]
    UnsupportedRoute,
    #[error("需要重新提供凭据")]
    CredentialsRequired,
    #[error("站点身份未建立或已经过期")]
    SessionExpired,
    #[error("返回数据不是有效 JSON")]
    InvalidJson,
    #[error("{0}失败，请检查网络连接和证书")]
    Network(&'static str),
    #[error("{0}返回 HTTP {1}")]
    Http(&'static str, StatusCode),
    #[error("{0}")]
    Unexpected(&'static str),
    #[error("学校要求图形验证码，需要用户交互")]
    CaptchaRequired,
    #[error("学校要求二次验证，需要用户交互")]
    MfaRequired,
    #[error("学校要求选择身份，需要用户交互")]
    IdentityRequired,
    #[error("CAS 未完成认证，已停止，不会重复提交密码")]
    Rejected,
    #[error("初始身份探测无法连接")]
    ProbeUnavailable,
    #[error("请求发送失败")]
    Transport,
}

use Error::{Http, Network, Unexpected};

// 错误信息只保留阶段和状态码。CAS 跳转地址可能带一次性票据。
pub async fn send(req: RequestBuilder, stage: &'static str) -> Result<Response> {
    req.send().await.map_err(|_| Network(stage))
}

pub async fn body(mut response: Response, stage: &'static str, max: usize) -> Result<Vec<u8>> {
    if response.status() != StatusCode::OK {
        return Err(Http(stage, response.status()));
    }
    let mut data = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| Network(stage))? {
        if data.len() + part.len() > max {
            return Err(Unexpected("响应超过预期大小"));
        }
        data.extend_from_slice(&part);
    }
    Ok(data)
}

pub fn origin_is(url: &Url, origin: &str) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.origin().ascii_serialization() == origin
}

pub fn location(resp: &Response) -> Result<Url> {
    resp.headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| resp.url().join(v).ok())
        .ok_or(Unexpected("登录跳转地址无效"))
}
