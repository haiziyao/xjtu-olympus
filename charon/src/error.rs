use thiserror::Error;

#[derive(Debug, Error)]
pub enum CharonError {
    #[error("查询 Atlas 路由失败: {0}")]
    AtlasQuery(String),

    #[error("服务 {group}/{service} 当前没有可用的 HTTP/HTTPS 健康实例")]
    NoHealthyInstances { group: String, service: String },

    #[error("无效 URL: {0}")]
    InvalidUrl(String),

    #[error("不支持的 WebVPN 路由协议或格式: {0}")]
    UnsupportedWebVpnUrl(String),

    #[error("校内直连失败: {0}")]
    DirectFailed(String),

    #[error("WebVPN 未登录或会话已过期，请先登录西交账号")]
    WebVpnAuthRequired,

    #[error("校园登录失败: {0}")]
    LoginFailed(String),

    #[error("需要图形验证码，暂无法自动完成登录")]
    CaptchaRequired,

    #[error("需要二次验证（MFA），暂无法自动完成登录")]
    MfaRequired,

    #[error("WebVPN 请求失败: {0}")]
    WebVpnFailed(String),

    #[error("私有 DNS 错误: {0}")]
    Dns(String),

    #[error("未获得管理员授权，已停止本次操作")]
    AuthorizationDenied,

    #[error("系统 Split DNS 配置错误: {0}")]
    PlatformDns(String),

    #[error("HTTP 请求错误: {0}")]
    Http(#[from] reqwest::Error),
}
