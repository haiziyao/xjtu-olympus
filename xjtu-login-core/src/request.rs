use crate::{
    AccessMode, AccountContext, Error, Result, Service, auth,
    endpoints::WEBVPN,
    http::{location, origin_is},
    webvpn::address,
};
use reqwest::{
    Method, Response,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde::Serialize;
use std::time::Duration;
use url::Url;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccessPolicy {
    #[default]
    Auto,
    Direct,
    WebVpn,
}

/// 可长期复用。选择通道和取得会话均推迟至 send。
#[derive(Clone)]
pub struct Requester {
    ctx: AccountContext,
    policy: AccessPolicy,
    authenticate: bool,
    binding: Option<(AccessMode, std::sync::Weak<crate::session::RouteSession>)>,
}

impl AccountContext {
    pub fn requester(&self) -> Requester {
        Requester {
            ctx: self.clone(),
            policy: AccessPolicy::Auto,
            authenticate: true,
            binding: None,
        }
    }

    /// 默认按需认证和选路。多次调用可复用当前账号会话。
    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.requester().get(url)
    }
}

macro_rules! methods {
    ($($name:ident => $method:ident),*) => {$(
        pub fn $name(&self,url:impl AsRef<str>)->RequestBuilder {
            self.request(Method::$method,url)
        }
    )*}
}

impl Requester {
    pub fn policy(mut self, policy: AccessPolicy) -> Self {
        self.policy = policy;
        self
    }
    pub fn direct(self) -> Self {
        self.policy(AccessPolicy::Direct)
    }
    pub fn webvpn(self) -> Self {
        self.policy(AccessPolicy::WebVpn)
    }
    /// 关闭后仍使用已有 Cookie，不执行认证或认证恢复。
    pub fn auto_login(mut self, enable: bool) -> Self {
        self.authenticate = enable;
        self
    }

    methods!(get=>GET,post=>POST,put=>PUT,delete=>DELETE,patch=>PATCH,head=>HEAD);

    pub fn request(&self, method: Method, url: impl AsRef<str>) -> RequestBuilder {
        let url = Url::parse(url.as_ref())
            .map_err(|_| Error::InvalidRequest)
            .and_then(|u| {
                if matches!(u.scheme(), "http" | "https")
                    && u.has_host()
                    && u.username().is_empty()
                    && u.password().is_none()
                {
                    Ok(u)
                } else {
                    Err(Error::InvalidRequest)
                }
            });
        RequestBuilder {
            requester: self.clone(),
            method,
            url,
            headers: HeaderMap::new(),
            body: None,
            timeout: None,
        }
    }
}

/// 构造阶段仅保存逻辑请求，不缓存通道或 Client。
#[must_use]
pub struct RequestBuilder {
    requester: Requester,
    method: Method,
    url: Result<Url>,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    timeout: Option<Duration>,
}

impl RequestBuilder {
    pub fn header(mut self, key: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        match (
            HeaderName::from_bytes(key.as_ref().as_bytes()),
            HeaderValue::from_str(value.as_ref()),
        ) {
            (Ok(k), Ok(v)) => {
                self.headers.insert(k, v);
            }
            _ => self.url = Err(Error::InvalidRequest),
        }
        self
    }
    pub fn headers(mut self, headers: HeaderMap) -> Self {
        self.headers.extend(headers);
        self
    }
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
    pub fn body(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.body = Some(data.into());
        self
    }
    pub fn query<T: Serialize + ?Sized>(mut self, data: &T) -> Self {
        self.url = self.url.and_then(|mut url| {
            let q = serde_urlencoded::to_string(data).map_err(|_| Error::InvalidRequest)?;
            url.query_pairs_mut()
                .extend_pairs(url::form_urlencoded::parse(q.as_bytes()));
            Ok(url)
        });
        self
    }
    pub fn form<T: Serialize + ?Sized>(mut self, data: &T) -> Self {
        match serde_urlencoded::to_string(data) {
            Ok(data) => self
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(data),
            Err(_) => {
                self.url = Err(Error::InvalidRequest);
                self
            }
        }
    }
    pub fn json<T: Serialize + ?Sized>(mut self, data: &T) -> Self {
        match serde_json::to_vec(data) {
            Ok(data) => self.header(CONTENT_TYPE, "application/json").body(data),
            Err(_) => {
                self.url = Err(Error::InvalidRequest);
                self
            }
        }
    }

    /// 返回原始响应，extensions 中包含实际使用的 AccessMode。业务跳转不自动跟随。
    pub async fn send(self) -> Result<Response> {
        self.execute(|response| async { Ok((response, false)) })
            .await
    }

    async fn execute<T, F, Fut>(&self, decode: F) -> Result<T>
    where
        F: Fn(Response) -> Fut,
        Fut: Future<Output = Result<(T, bool)>>,
    {
        let url = self.url.as_ref().map_err(Clone::clone)?;
        let mut choice = self.requester.policy.start(&self.requester.ctx, url).await;
        let first = self.attempt(url, &mut choice, true, &decode).await;
        if self.read_only() && first.is_err() && choice.fallback() {
            return self.attempt(url, &mut choice, true, &decode).await;
        }
        first
    }

    #[cfg(feature = "service")]
    pub(crate) async fn send_once(self) -> Result<Response> {
        let url = self.url.as_ref().map_err(Clone::clone)?;
        let mut choice = self.requester.policy.start(&self.requester.ctx, url).await;
        // 即使是 GET 也可能写入。授权准备后禁止通道回退、重定向和认证重放。
        self.attempt(url, &mut choice, false, &|response| async {
            Ok((response, false))
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) async fn send_on(self, choice: &mut crate::routing::Choice) -> Result<Response> {
        let url = self.url.as_ref().map_err(Clone::clone)?;
        self.attempt(url, choice, true, &|response| async {
            Ok((response, false))
        })
        .await
    }

    /// GET/POST 等请求的 JSON 快捷入口，拒绝非成功 HTTP 状态和 HTML。
    pub async fn send_json(self) -> Result<serde_json::Value> {
        let check = self.requester.authenticate
            && self.url.as_ref().ok().and_then(Service::for_url).is_some();
        let ctx = &self.requester.ctx;
        let endpoint = self.url.as_ref().ok().and_then(auth::identity_endpoint);
        self.execute(|response| async move {
            let value = json_body(response).await?;
            let expired = check && auth::expired_json(&value);
            if !expired && let Some(site) = endpoint {
                auth::validate_identity(ctx, Some(site), &value)?;
            }
            Ok((value, expired))
        })
        .await
    }

    #[cfg(feature = "service")]
    pub(crate) fn logical_target(&self) -> Result<(&Method, &Url)> {
        Ok((&self.method, self.url.as_ref().map_err(Clone::clone)?))
    }

    pub(crate) fn read_only(&self) -> bool {
        matches!(self.method, Method::GET | Method::HEAD) && self.body.is_none()
    }

    fn safe_service_read(&self, url: &Url) -> bool {
        if self.requester.binding.is_none() {
            return false;
        }
        use crate::RouteTarget::*;
        match crate::RouteTarget::identify(url) {
            Some(Library) => {
                matches!(url.path(), "/qseat" | "/qspace")
                    || (url.path() == "/my/" && url.query().is_none())
            }
            Some(Undergraduate | Postgraduate) => matches!(
                url.path(),
                "/sa/student/service/timetable/semesters" | "/sa/student/service/timetable/weekly"
            ),
            _ => false,
        }
    }

    async fn attempt<T, F, Fut>(
        &self,
        url: &Url,
        choice: &mut crate::routing::Choice,
        allow_recovery: bool,
        decode: &F,
    ) -> Result<T>
    where
        F: Fn(Response) -> Fut,
        Fut: Future<Output = Result<(T, bool)>>,
    {
        let ctx = &self.requester.ctx;
        let mode = choice.mode;
        let route = ctx.route(mode);
        if let Some((bound, generation)) = &self.requester.binding
            && (*bound != mode || !generation.ptr_eq(&std::sync::Arc::downgrade(&route)))
        {
            return Err(Error::SessionExpired);
        }
        let target = address(mode, url)?;
        let site = Service::for_url(url);
        let auth = self.requester.authenticate;
        for attempt in 0..2 {
            if auth {
                auth::prepare(ctx, &route, mode, site).await?;
            }
            let gw = route.generation(None);
            let current = site.and_then(|s| route.generation(Some(s)));
            let mut request = choice
                .client(&route)
                .request(self.method.clone(), target.clone())
                .headers(self.headers.clone());
            if let Some(data) = &self.body {
                request = request.body(data.clone())
            }
            if let Some(timeout) = self.timeout {
                request = request.timeout(timeout)
            }
            let safe = allow_recovery
                && self.read_only()
                && (crate::RouteTarget::safe_entry(url) || self.safe_service_read(url));
            let mut response = choice.send(request, safe).await?;
            response.extensions_mut().insert(mode);
            if !auth {
                return decode(response).await.map(|(out, _)| out);
            }
            let redirect = auth::login_redirect(&response);
            let gateway = mode == AccessMode::WebVpn
                && ((redirect
                    && location(&response)
                        .is_ok_and(|u| origin_is(&u, WEBVPN) && u.path() == "/login"))
                    || (origin_is(url, WEBVPN) && response.status() == 401));
            let retry = allow_recovery && self.read_only() && attempt == 0;
            if gateway && let Some(id) = gw {
                route.expire(None, &id);
            } else if (redirect || response.status() == 401)
                && let Some(id) = current.as_ref()
            {
                route.expire(site, id);
            } else {
                let decoded = decode(response).await;
                if matches!(
                    decoded,
                    Err(Error::IdentityMissing | Error::IdentityMismatch)
                ) && let Some(id) = current.as_ref()
                {
                    route.expire(site, id)
                }
                let (output, expired) = decoded?;
                if !expired {
                    return Ok(output);
                }
                if let Some(id) = current.as_ref() {
                    route.expire(site, id)
                }
                if !retry {
                    return Err(Error::SessionExpired);
                }
                continue;
            }
            if !retry {
                return decode(response).await.map(|(out, _)| out);
            }
        }
        unreachable!()
    }
}

pub(crate) async fn json_body(response: Response) -> Result<serde_json::Value> {
    if !response.status().is_success() {
        return Err(Error::Http("读取 JSON", response.status()));
    }
    response.json().await.map_err(|_| Error::InvalidJson)
}

impl AccessPolicy {
    pub(crate) fn for_origin(self, url: &Url) -> Self {
        if self != Self::Auto {
            return self;
        }
        if origin_is(url, WEBVPN) {
            return Self::WebVpn;
        }
        if crate::RouteTarget::identify(url).is_some() {
            Self::Auto
        } else {
            Self::Direct
        }
    }
}

impl Requester {
    /// 查看指定逻辑地址的预计通道。只读取本地偏好，不发出请求。
    pub async fn mode_for(&self, url: impl AsRef<str>) -> Result<AccessMode> {
        let request = self.get(url);
        Ok(self.policy.expected(&self.ctx, &request.url?))
    }
}

impl Requester {
    pub(crate) fn bind(
        mut self,
        mode: AccessMode,
        route: &std::sync::Arc<crate::session::RouteSession>,
    ) -> Self {
        self.policy = match mode {
            AccessMode::Direct => AccessPolicy::Direct,
            AccessMode::WebVpn => AccessPolicy::WebVpn,
        };
        self.authenticate = false;
        self.binding = Some((mode, std::sync::Arc::downgrade(route)));
        self
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    use AccessPolicy::{Auto, Direct, WebVpn};
    #[test]
    fn only_exact_origins_enable_fallback() {
        for u in [
            "https://bk-kq.xjtu.edu.cn:443/sa/student",
            "https://yjs-kq.xjtu.edu.cn/",
            "http://rg.lib.xjtu.edu.cn:8086/qseat?sp=A",
            "http://gste.xjtu.edu.cn/login.do",
        ] {
            let url = Url::parse(u).unwrap();
            assert_eq!(Auto.for_origin(&url), Auto);
            assert_eq!(Direct.for_origin(&url), Direct);
            assert_eq!(WebVpn.for_origin(&url), WebVpn);
        }
        for u in [
            crate::endpoints::LMS_PROFILE,
            crate::endpoints::JWXT_USER,
            "https://bk-kq.xjtu.edu.cn.evil.test",
            "https://bk-kq.xjtu.edu.cn:8443/",
            "http://rg.lib.xjtu.edu.cn/",
            "https://rg.lib.xjtu.edu.cn:8086/",
            "http://10.2.3.4/",
            "https://unknown.xjtu.edu.cn/",
        ] {
            assert_eq!(Auto.for_origin(&Url::parse(u).unwrap()), Direct);
        }
        assert_eq!(Auto.for_origin(&Url::parse(WEBVPN).unwrap()), WebVpn);
    }
}
