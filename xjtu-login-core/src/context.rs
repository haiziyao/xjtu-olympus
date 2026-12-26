use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use reqwest::{Client, header::HeaderValue, redirect::Policy};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::auth::challenge::Handler;
use crate::session::{RouteSession, Sessions};
use crate::{AccessMode, Account, AuthState, Service};

const DEFAULT_USER_AGENT: &str = "xjtu-login-core";

#[derive(Debug, Error)]
pub enum ContextError {
    #[error("无法读取本机设备名，请提供 device_name 或 visitor_id")]
    DeviceNameUnavailable,
    #[error("用户名和设备名不能为空，设备名不能含控制字符")]
    InvalidDeviceInput,
    #[error("设备标识无效，请检查配置")]
    InvalidVisitorId,
    #[error("预期学号不能为空或包含控制字符")]
    InvalidStudentNumber,
    #[error("User-Agent 不能为空或包含非法字符")]
    InvalidUserAgent,
    #[error("初始化 HTTP 客户端失败")]
    Client(#[from] reqwest::Error),
}

struct ClientConfig {
    user_agent: HeaderValue,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
}

impl ClientConfig {
    fn session(&self, mode: AccessMode) -> Result<RouteSession, ContextError> {
        let jar = Arc::new(reqwest::cookie::Jar::default());
        let mut route = RouteSession::new(mode, self.client(jar.clone(), self.connect_timeout)?);
        let limit = crate::routing::CONNECT_LIMIT;
        if mode == AccessMode::Direct && self.connect_timeout.is_none_or(|t| t > limit) {
            // reqwest 的连接时限只能按客户端配置；共享同代 Cookie，不缩短读取或手动直连时限。
            route.campus = Some(self.client(jar, Some(limit))?);
        }
        Ok(route)
    }

    fn client(
        &self,
        jar: Arc<reqwest::cookie::Jar>,
        connect: Option<Duration>,
    ) -> Result<Client, ContextError> {
        let mut builder = Client::builder()
            .cookie_provider(jar)
            // 考勤入口的 HTTP/1.1 CSP 存在折行。
            .http1_allow_obsolete_multiline_headers_in_responses(true)
            .user_agent(self.user_agent.clone())
            .referer(false)
            .retry(reqwest::retry::never())
            .redirect(Policy::none());
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(timeout) = connect {
            builder = builder.connect_timeout(timeout);
        }
        Ok(builder.build()?)
    }
}

/// 创建上下文前设置两个通道共用的 HTTP 配置。
pub struct AccountContextBuilder {
    account: Account,
    expected_student_number: Option<String>,
    user_agent: String,
    visitor_id: Option<String>,
    device_name: Option<String>,
    handler: Option<Handler>,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
}

impl AccountContextBuilder {
    /// 使用登录别名时，可显式绑定可信学号，避免依赖首次返回的学号。
    pub fn expected_student_number(mut self, number: impl Into<String>) -> Self {
        self.expected_student_number = Some(number.into());
        self
    }

    /// 指定用于派生设备号的稳定名称。默认读取系统设备名。
    pub fn device_name(mut self, name: impl Into<String>) -> Self {
        self.device_name = Some(name.into());
        self
    }

    /// 直接提供设备号，优先于 device_name。不会读取系统设备名或保存该值。
    pub fn visitor_id(mut self, id: impl Into<String>) -> Self {
        self.visitor_id = Some(id.into());
        self
    }

    /// 处理本次登录的验证挑战。只有明确返回 SendSms 才发送短信。
    /// 处理器内不要重入同一通道的登录流程。
    pub fn on_challenge<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::Challenge) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::Answer> + Send + 'static,
    {
        self.handler = Some(Box::new(move |event| Box::pin(handler(event))));
        self
    }

    pub fn user_agent(mut self, value: impl Into<String>) -> Self {
        self.user_agent = value.into();
        self
    }

    pub fn timeout(mut self, value: Duration) -> Self {
        self.timeout = Some(value);
        self
    }

    pub fn connect_timeout(mut self, value: Duration) -> Self {
        self.connect_timeout = Some(value);
        self
    }

    /// 仅创建本地客户端，不联网、不校验密码。
    pub fn build(self) -> Result<AccountContext, ContextError> {
        if self.user_agent.trim().is_empty() {
            return Err(ContextError::InvalidUserAgent);
        }
        let config = ClientConfig {
            user_agent: HeaderValue::from_str(&self.user_agent)
                .map_err(|_| ContextError::InvalidUserAgent)?,
            timeout: self.timeout,
            connect_timeout: self.connect_timeout,
        };
        let visitor_id = match self.visitor_id {
            Some(id) if id.trim().is_empty() || id.chars().any(char::is_control) => {
                return Err(ContextError::InvalidVisitorId);
            }
            Some(id) => id,
            None => {
                let device_name = match self.device_name {
                    Some(name) => name,
                    None => crate::device::local_name()?,
                };
                crate::derive_visitor_id(self.account.username(), &device_name)?
            }
        };
        let student_number = OnceLock::new();
        if let Some(expected) = self.expected_student_number {
            let number = expected.trim();
            if number.is_empty() || number.chars().any(char::is_control) {
                return Err(ContextError::InvalidStudentNumber);
            }
            let _ = student_number.set(number.to_owned());
        } else if self.account.username().bytes().all(|b| b.is_ascii_digit()) {
            let _ = student_number.set(self.account.username().to_owned());
        }
        let sessions = Sessions::new(
            config.session(AccessMode::Direct)?,
            config.session(AccessMode::WebVpn)?,
        );
        let (username, password) = self.account.into_parts();
        Ok(AccountContext {
            inner: Arc::new(AccountInner {
                username,
                student_number,
                handler: self.handler,
                visitor_id,
                password: Mutex::new(Some(password)),
                config,
                sessions,
                routes: Default::default(),
            }),
        })
    }
}

/// 每次构造独立的认证环境。只有克隆的句柄共享凭据及两条通道的会话。
#[derive(Clone)]
pub struct AccountContext {
    inner: Arc<AccountInner>,
}

struct AccountInner {
    username: String,
    student_number: OnceLock<String>,
    visitor_id: String,
    handler: Option<Handler>,
    password: Mutex<Option<Zeroizing<String>>>,
    config: ClientConfig,
    sessions: Sessions,
    routes: crate::routing::Routes,
}

impl AccountContext {
    pub fn new(account: Account) -> Result<Self, ContextError> {
        Self::builder(account).build()
    }

    /// ```
    /// use xjtu_login_core::{Account, AccountContext};
    /// use std::time::Duration;
    /// let ctx = AccountContext::builder(Account::new("student", "example".into())?)
    ///     .user_agent("Charon/0.1")
    ///     .connect_timeout(Duration::from_secs(5))
    ///     .build()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn builder(account: Account) -> AccountContextBuilder {
        AccountContextBuilder {
            account,
            expected_student_number: None,
            user_agent: DEFAULT_USER_AGENT.into(),
            visitor_id: None,
            device_name: None,
            handler: None,
            timeout: Some(Duration::from_secs(30)),
            connect_timeout: Some(Duration::from_secs(6)),
        }
    }

    /// 换网时清除各目标的通道偏好，不清除登录会话。
    pub fn clear_route_preferences(&self) {
        self.inner.routes.clear();
    }

    pub(crate) fn routes(&self) -> &crate::routing::Routes {
        &self.inner.routes
    }

    pub(crate) fn route(&self, mode: AccessMode) -> Arc<RouteSession> {
        self.inner.sessions.current(mode)
    }

    pub(crate) fn handler(&self) -> Option<&Handler> {
        self.inner.handler.as_ref()
    }
    /// 当前上下文的设备标识，避免将其写入日志。
    pub fn visitor_id(&self) -> &str {
        &self.inner.visitor_id
    }

    pub(crate) fn password(&self) -> crate::Result<Zeroizing<String>> {
        self.inner
            .password
            .lock()
            .expect("凭据锁已中毒")
            .clone()
            .ok_or(crate::Error::CredentialsRequired)
    }

    #[cfg(feature = "service")]
    pub(crate) fn has_student_number(&self) -> bool {
        self.inner.student_number.get().is_some()
    }

    /// 仅用于明确表示学号的字段，不适用于门户用户名、显示名或站点内部 ID。
    /// 数字登录名默认用作学号。别名未显式指定预期学号时，首次观测后禁止切换。
    pub fn check_student_number(&self, number: &str) -> crate::Result<()> {
        let number = number.trim();
        if number.is_empty() || number.chars().any(char::is_control) {
            return Err(crate::Error::IdentityMissing);
        }
        let expected = self.inner.student_number.get_or_init(|| number.to_owned());
        if expected != number {
            return Err(crate::Error::IdentityMismatch);
        }
        Ok(())
    }
    pub fn username(&self) -> &str {
        &self.inner.username
    }

    /// 擦除所有克隆共享的已存密码。保留现有会话，无法撤回在途认证。
    pub fn forget_password(&self) {
        self.inner.password.lock().expect("凭据锁已中毒").take();
    }

    /// 只读本地状态，不探测站点。
    pub fn auth_state(&self, mode: AccessMode, service: Service) -> AuthState {
        self.inner.sessions.current(mode).auth_state(service)
    }

    /// 最近一次已知的 WebVPN 网关状态，独立于具体站点。
    pub fn gateway_state(&self) -> AuthState {
        self.inner.sessions.gateway_state()
    }

    /// 替换指定通道的本地会话，保留密码。失败时原会话不变。
    /// 在途请求可自然完成，此操作不会注销服务端会话。
    pub fn clear_session(&self, mode: AccessMode) -> Result<(), ContextError> {
        self.inner
            .sessions
            .replace(mode, self.inner.config.session(mode)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
