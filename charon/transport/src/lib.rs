#![forbid(unsafe_code)]
//! Atlas 指定上游。认证只在 Login Core 内进行，浏览器和网关不共享请求头。
use std::{net::IpAddr, time::Duration};

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode as Code, Uri, header},
    response::Response,
};
use charon_core::atlas::Endpoint;
use tokio::time::timeout;
use url::{Position, Url};
use xjtu_login_core::AccountContext;

mod channel;
pub use channel::Selector;

mod html;

const LIMIT: usize = 8 * 1024 * 1024;

/// An in-process opt-in for the public OpenLife catalog. This only bounds
/// direct header wait. It never grants permission to replay the POST.
#[derive(Debug, Clone, Copy)]
pub struct CatalogDirectTimeout(pub Duration);

fn catalog_direct_timeout(req: &Request) -> Option<Duration> {
    let limit = req.extensions().get::<CatalogDirectTimeout>()?.0;
    (req.method() == Method::POST
        && req.uri() == "/api/index"
        && req
            .headers()
            .get(header::HOST)
            .is_some_and(|host| host == "openlife.hub.xjtu.cn"))
    .then_some(limit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardError {
    route_failure: bool,
    pub status: Code,
    pub reason: &'static str,
}

impl ForwardError {
    const fn new(status: Code, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            route_failure: false,
        }
    }

    const fn route(status: Code, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            route_failure: true,
        }
    }

    pub fn refresh_worthy(&self) -> bool {
        self.route_failure
    }

    const fn gateway(reason: &'static str) -> Self {
        Self::new(Code::BAD_GATEWAY, reason)
    }
}

const TIMEOUT: ForwardError = ForwardError::route(Code::GATEWAY_TIMEOUT, "等待上游响应超时");
const REDIRECT: ForwardError = ForwardError::gateway("上游重定向目标无效或不允许访问");

fn login_error(error: xjtu_login_core::Error) -> ForwardError {
    use xjtu_login_core::Error::*;
    // 网络错误和认证异常可能带有站点信息。仅使用固定分类，不传递原始文本。
    ForwardError::gateway(match error {
        Transport => return ForwardError::route(Code::BAD_GATEWAY, "连接上游或发送请求失败"),
        Network(_) | ProbeUnavailable => "无法连接认证服务",
        SessionExpired => "登录会话已过期",
        CredentialsRequired => "登录凭据不可用",
        Rejected => "登录被拒绝",
        CaptchaRequired => "登录需要图形验证码",
        MfaRequired => "登录需要二次验证",
        IdentityRequired => "登录需要选择身份",
        IdentityMissing | IdentityMismatch => "登录身份校验失败",
        UnsupportedRoute => "目标不支持当前访问通道",
        InvalidRequest => "上游请求参数无效",
        InvalidJson | Unexpected(_) | Http(_, _) => "认证服务返回异常响应",
    })
}

pub async fn forward(
    ctx: &AccountContext,
    endpoint: Endpoint,
    selector: &Selector,
    req: Request,
    hosts: &[(Endpoint, String)],
    mut selected: impl FnMut(Endpoint, bool),
) -> Result<Response, ForwardError> {
    // 当前部署只接受校内 10/8 中的服务。拒绝回环、本机链路和公网目标。
    if !matches!(endpoint.addr.ip(), IpAddr::V4(ip) if ip.octets()[0] == 10)
        || endpoint.addr.port() == 0
    {
        return Err(ForwardError::gateway("上游地址或端口不在允许范围内"));
    }
    let forward = dispatch(ctx, selector, endpoint, req, |direct, req| {
        selected(endpoint, direct);
        send(ctx, endpoint, direct, req, hosts)
    });
    timeout(Duration::from_secs(45), forward)
        .await
        .map_err(|_| ForwardError::route(Code::GATEWAY_TIMEOUT, "转发总耗时超限"))?
}

async fn dispatch<F: Future<Output = Result<Response, ForwardError>>>(
    ctx: &AccountContext,
    selector: &Selector,
    endpoint: Endpoint,
    req: Request,
    mut attempt: impl FnMut(bool, Request) -> F,
) -> Result<Response, ForwardError> {
    let retry = retry_request(&req);
    let choice = selector.select(ctx, endpoint, retry.is_some()).await;
    if !choice.direct {
        return attempt(false, req).await;
    }
    // Let a slow catalog attempt reach finish(false) before the caller's
    // outer deadline. A subsequent user action can then select WebVPN.
    let catalog_limit = catalog_direct_timeout(&req);
    let first = attempt(true, req);
    let result = if let Some(limit) = catalog_limit {
        timeout(limit, first).await.unwrap_or(Err(TIMEOUT))
    } else if choice.first_read() {
        timeout(Duration::from_millis(1500), first)
            .await
            .unwrap_or(Err(TIMEOUT))
    } else {
        first.await
    };
    if result.as_ref().is_err_and(ForwardError::refresh_worthy) {
        choice.finish(false).await;
        if let Some(retry) = retry {
            return attempt(false, retry).await;
        }
    } else if result.is_ok() {
        choice.finish(true).await;
    }
    result
}

// Never retry a write or replay a body, even if it uses GET.
fn retry_request(req: &Request) -> Option<Request> {
    use http_body::Body as _;
    if !matches!(req.method(), &Method::GET | &Method::HEAD)
        || !req.body().is_end_stream()
        || req.body().size_hint().exact() != Some(0)
    {
        return None;
    }
    let mut retry = Request::builder()
        .method(req.method())
        .uri(req.uri())
        .version(req.version())
        .body(Body::empty())
        .ok()?;
    *retry.headers_mut() = req.headers().clone();
    Some(retry)
}

fn target(endpoint: Endpoint, uri: &Uri) -> Result<Url, Code> {
    let path = uri.path_and_query().ok_or(Code::BAD_REQUEST)?.as_str();
    if uri.scheme().is_some() || uri.authority().is_some() || !path.starts_with('/') {
        return Err(Code::BAD_REQUEST);
    }
    let scheme = if endpoint.https { "https" } else { "http" };
    // 不用 join，防止 //host 被解释成新 authority。
    Url::parse(&format!("{scheme}://{}{path}", endpoint.addr)).map_err(|_| Code::BAD_REQUEST)
}

fn location(base: &Url, next: &Url) -> Result<HeaderValue, Code> {
    // 浏览器会把 //host 视为跨站跳转。
    if next.origin() != base.origin()
        || next.path().starts_with("//")
        || !next.username().is_empty()
        || next.password().is_some()
    {
        return Err(Code::BAD_GATEWAY);
    }
    HeaderValue::from_str(&next[Position::BeforePath..]).map_err(|_| Code::BAD_GATEWAY)
}

fn copy_headers(headers: &HeaderMap, allowed: &[&'static str]) -> HeaderMap {
    let mut result = HeaderMap::new();
    for &key in allowed {
        for value in headers.get_all(key) {
            result.append(key, value.clone());
        }
    }
    result
}

// Login Core attaches credentials outside the browser. Only explicitly public
// assets may outlive that session, and only in the browser's private cache.
fn browser_cache(method: &Method, status: Code, headers: &HeaderMap) -> Option<HeaderValue> {
    if !matches!(*method, Method::GET | Method::HEAD)
        || !matches!(status, Code::OK | Code::NOT_MODIFIED)
        || headers.contains_key(header::SET_COOKIE)
        || headers.contains_key(header::CONTENT_DISPOSITION)
    {
        return None;
    }
    for value in headers.get_all(header::VARY) {
        for key in value.to_str().ok()?.split(',') {
            if !matches!(
                key.trim().to_ascii_lowercase().as_str(),
                "accept" | "accept-encoding" | "accept-language"
            ) {
                return None;
            }
        }
    }
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    if let Some(value) = types.next() {
        let mime = value
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim()
            .to_ascii_lowercase();
        if types.next().is_some()
            || !(mime.starts_with("image/")
                || mime.starts_with("font/")
                || matches!(
                    mime.as_str(),
                    "text/css"
                        | "text/javascript"
                        | "application/javascript"
                        | "application/wasm"
                        | "application/octet-stream"
                ))
        {
            return None;
        }
    } else if status != Code::NOT_MODIFIED {
        return None;
    }

    let mut public = false;
    let mut age = None;
    let mut policy = String::from("private");
    for value in headers.get_all(header::CACHE_CONTROL) {
        for item in value.to_str().ok()?.split(',') {
            let item = item.trim().to_ascii_lowercase();
            match item.as_str() {
                "public" => {
                    public = true;
                    continue;
                }
                "immutable" | "must-revalidate" | "no-transform" => {}
                _ => {
                    let seconds = item.strip_prefix("max-age=")?;
                    if age.is_some() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    age = Some(seconds.parse::<u64>().ok()?);
                }
            }
            policy.push_str(", ");
            policy.push_str(&item);
        }
    }
    if !public || age.is_none() {
        return None;
    }
    HeaderValue::from_str(&policy).ok()
}

async fn send(
    ctx: &AccountContext,
    endpoint: Endpoint,
    direct: bool,
    req: Request,
    hosts: &[(Endpoint, String)],
) -> Result<Response, ForwardError> {
    let (parts, body) = req.into_parts();
    let url =
        target(endpoint, &parts.uri).map_err(|status| ForwardError::new(status, "请求路径无效"))?;
    match parts.method {
        Method::GET | Method::HEAD | Method::OPTIONS => {}
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE => {
            let host = parts
                .headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .ok_or(ForwardError::new(Code::BAD_REQUEST, "请求主机名无效"))?;
            if !parts
                .headers
                .get(header::ORIGIN)
                .is_some_and(|origin| origin == format!("https://{host}").as_str())
            {
                return Err(ForwardError::new(Code::FORBIDDEN, "写请求来源校验失败"));
            }
        }
        _ => {
            return Err(ForwardError::new(
                Code::METHOD_NOT_ALLOWED,
                "不支持该请求方法",
            ));
        }
    }
    let headers = copy_headers(
        &parts.headers,
        &[
            "accept",
            "accept-language",
            "cache-control",
            "pragma",
            "content-type",
            "range",
            "if-range",
            "if-match",
            "if-none-match",
            "if-modified-since",
            "if-unmodified-since",
        ],
    );
    let body = to_bytes(body, LIMIT)
        .await
        .map_err(|_| ForwardError::new(Code::PAYLOAD_TOO_LARGE, "请求体过大或读取失败"))?;
    let requester = if direct {
        ctx.requester().direct()
    } else {
        ctx.requester().webvpn()
    };
    let mut request = requester
        .request(parts.method.clone(), url.as_str())
        .header("accept-encoding", "identity")
        .timeout(Duration::from_secs(45))
        .headers(headers);
    if !body.is_empty() {
        request = request.body(body.to_vec());
    }
    // 仅调用一次。Login Core 只允许无请求体的 GET/HEAD 在认证过期时重新登录。
    // Login Core 将底层超时也归为 Transport，单独限定等待响应头的时间。
    let mut upstream = timeout(Duration::from_secs(30), request.send())
        .await
        .map_err(|_| TIMEOUT)?
        .map_err(login_error)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = upstream.status();
    let no_store = HeaderValue::from_static("private, no-store");
    if matches!(upstream.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        let next = xjtu_login_core::redirect_target(&upstream).map_err(|_| REDIRECT)?;
        let value = if next.origin() == url.origin() {
            location(&url, &next).map_err(|_| REDIRECT)?
        } else {
            let name = html::service_host(&next, hosts).ok_or(REDIRECT)?;
            let path = location(&next, &next).map_err(|_| REDIRECT)?;
            HeaderValue::from_str(&format!(
                "https://{name}{}",
                path.to_str().map_err(|_| REDIRECT)?
            ))
            .map_err(|_| REDIRECT)?
        };
        response.headers_mut().insert(header::LOCATION, value);
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, no_store);
        return Ok(response);
    }
    *response.headers_mut() = copy_headers(
        upstream.headers(),
        &[
            "content-type",
            "content-encoding",
            "content-language",
            "content-disposition",
            "accept-ranges",
            "content-range",
            "etag",
            "last-modified",
            "age",
            "date",
            "vary",
            "content-security-policy",
            "x-content-type-options",
            "x-frame-options",
        ],
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        browser_cache(&parts.method, upstream.status(), upstream.headers()).unwrap_or(no_store),
    );
    let is_html = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/html"));
    if !direct && is_html && parts.method != Method::HEAD {
        if upstream
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| v != "identity")
        {
            return Err(ForwardError::gateway("不支持该网页压缩编码"));
        }
        if upstream.status() == Code::PARTIAL_CONTENT {
            return Err(ForwardError::gateway("无法还原分段网页响应"));
        }
        let mut data = Vec::new();
        while let Some(chunk) = upstream.chunk().await.map_err(|err| {
            if err.is_timeout() {
                TIMEOUT
            } else {
                ForwardError::gateway("读取上游网页响应失败")
            }
        })? {
            if data.len() + chunk.len() > LIMIT {
                return Err(ForwardError::gateway("上游网页超过大小限制"));
            }
            data.extend_from_slice(&chunk);
        }
        let page = html::restore(
            std::str::from_utf8(&data)
                .map_err(|_| ForwardError::gateway("上游网页编码不是 UTF-8"))?,
            hosts,
        )
        .map_err(|status| ForwardError::new(status, "还原 WebVPN 网页失败"))?;
        for key in [header::ETAG, header::ACCEPT_RANGES, header::LAST_MODIFIED] {
            response.headers_mut().remove(key);
        }
        *response.body_mut() = Body::from(page);
    } else {
        *response.body_mut() = Body::from_stream(upstream.bytes_stream());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use xjtu_login_core::Account;

    #[test]
    fn failures_are_distinct_and_redacted() {
        use xjtu_login_core::Error;
        let connection = login_error(Error::Transport);
        let expired = login_error(Error::SessionExpired);
        assert_ne!(connection.reason, expired.reason);
        assert_ne!(connection.reason, REDIRECT.reason);
        assert_eq!(TIMEOUT.status, Code::GATEWAY_TIMEOUT);
        assert_eq!(
            login_error(Error::Network("private")),
            login_error(Error::Network("other"))
        );
        assert_eq!(
            login_error(Error::Unexpected("sensitive")),
            ForwardError::gateway("认证服务返回异常响应")
        );
    }

    #[test]
    fn only_empty_reads_can_fall_back() {
        for method in ["GET", "HEAD", "POST", "DELETE", "PATCH", "PUT", "OPTIONS"] {
            for bytes in ["", "payload"] {
                let req = Request::builder()
                    .method(method)
                    .uri("/data?k=v")
                    .body(Body::from(bytes))
                    .unwrap();
                assert_eq!(
                    retry_request(&req).is_some(),
                    bytes.is_empty() && matches!(method, "GET" | "HEAD")
                );
            }
        }
        assert!(login_error(xjtu_login_core::Error::Transport).refresh_worthy());
        assert!(!login_error(xjtu_login_core::Error::SessionExpired).refresh_worthy());
        assert!(!REDIRECT.refresh_worthy());
    }

    fn fixture() -> (AccountContext, Selector, Endpoint) {
        let ctx = AccountContext::builder(Account::new("test", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap();
        let endpoint = Endpoint {
            addr: "10.0.0.5:80".parse().unwrap(),
            https: false,
        };
        (ctx, Selector::default(), endpoint)
    }

    #[test]
    fn catalog_budget_requires_a_typed_opt_in_and_exact_route() {
        let host = "openlife.hub.xjtu.cn";
        let limit = Duration::from_secs(3);
        for (method, path, target, tagged, expected) in [
            ("POST", "/api/index", host, true, Some(limit)),
            ("POST", "/api/index", host, false, None),
            ("POST", "/api/index", "chat.hub.xjtu.cn", true, None),
            ("POST", "/api/index?q=x", host, true, None),
            ("POST", "/api/posts", host, true, None),
            ("POST", "/api/reactions", host, true, None),
            ("GET", "/api/index", host, true, None),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, target)
                .header("x-catalog-direct-timeout", "3")
                .body(Body::from("{}"))
                .unwrap();
            if tagged {
                request.extensions_mut().insert(CatalogDirectTimeout(limit));
            }
            assert_eq!(catalog_direct_timeout(&request), expected);
            assert!(retry_request(&request).is_none());
        }
    }

    #[tokio::test]
    async fn slow_catalog_cools_direct_without_replay_or_shortening_gateway_wait() {
        let (ctx, selector, endpoint) = fixture();
        let catalog = || {
            Request::post("/api/index")
                .header(header::HOST, "openlife.hub.xjtu.cn")
                .extension(CatalogDirectTimeout(Duration::from_millis(20)))
                .body(Body::from("{}"))
                .unwrap()
        };
        let mut attempts = Vec::new();
        let mut send = |direct: bool, _: Request| {
            attempts.push(direct);
            async move {
                if direct {
                    std::future::pending::<()>().await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(Response::new(Body::empty()))
            }
        };
        let first = timeout(
            Duration::from_secs(1),
            dispatch(&ctx, &selector, endpoint, catalog(), &mut send),
        )
        .await
        .expect("direct attempt must finish before the caller times out");
        assert_eq!(first.unwrap_err(), TIMEOUT);
        timeout(
            Duration::from_secs(1),
            dispatch(&ctx, &selector, endpoint, catalog(), &mut send),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempts, [true, false]);
    }

    #[tokio::test]
    async fn cold_read_timeout_falls_back_once_and_next_request_skips_direct() {
        let (ctx, selector, endpoint) = fixture();
        let mut attempts = Vec::new();
        for _ in 0..2 {
            let req = Request::builder().uri("/home").body(Body::empty()).unwrap();
            dispatch(&ctx, &selector, endpoint, req, |direct, req| {
                attempts.push(direct);
                assert_eq!(req.uri(), "/home");
                async move {
                    if direct {
                        std::future::pending::<()>().await;
                    }
                    Ok(Response::new(Body::empty()))
                }
            })
            .await
            .unwrap();
        }
        assert_eq!(attempts, [true, false, false]);
    }

    #[tokio::test]
    async fn failed_send_never_replays_a_write_or_body() {
        for (method, body, expected) in [
            ("GET", "", 2),
            ("HEAD", "", 2),
            ("GET", "payload", 1),
            ("HEAD", "payload", 1),
            ("POST", "", 1),
            ("PUT", "payload", 1),
            ("DELETE", "", 1),
        ] {
            let (ctx, selector, endpoint) = fixture();
            let req = Request::builder()
                .method(method)
                .body(Body::from(body))
                .unwrap();
            let mut attempts = Vec::new();
            let result = dispatch(&ctx, &selector, endpoint, req, |direct, _| {
                attempts.push(direct);
                std::future::ready(Err(login_error(xjtu_login_core::Error::Transport)))
            })
            .await;
            assert!(result.is_err());
            assert_eq!(attempts.len(), expected, "{method} {body}");
            assert!(attempts[0]);
            if expected == 2 {
                assert!(!attempts[1]);
            }
            assert!(!selector.select(&ctx, endpoint, false).await.direct);
        }
    }

    #[tokio::test]
    async fn upstream_http_and_login_errors_do_not_change_routes() {
        let (ctx, selector, endpoint) = fixture();
        let mut attempts = Vec::new();
        for status in [
            Code::BAD_GATEWAY,
            Code::UNAUTHORIZED,
            Code::SERVICE_UNAVAILABLE,
        ] {
            let result = dispatch(
                &ctx,
                &selector,
                endpoint,
                Request::new(Body::empty()),
                |direct, _| {
                    attempts.push(direct);
                    std::future::ready(Ok(Response::builder()
                        .status(status)
                        .body(Body::empty())
                        .unwrap()))
                },
            )
            .await
            .unwrap();
            assert_eq!(result.status(), status);
        }
        let err = login_error(xjtu_login_core::Error::Rejected);
        let result = dispatch(
            &ctx,
            &selector,
            endpoint,
            Request::new(Body::empty()),
            |direct, _| {
                attempts.push(direct);
                std::future::ready(Err(err))
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), err);
        assert_eq!(attempts, [true; 4]);
        assert!(selector.select(&ctx, endpoint, true).await.direct);
    }

    #[test]
    fn pinned_origin_and_redirects() {
        let endpoint = Endpoint {
            addr: "10.0.0.10:8080".parse().unwrap(),
            https: false,
        };
        let url = target(endpoint, &"//example.com/a?x=1".parse().unwrap()).unwrap();
        assert_eq!(url.as_str(), "http://10.0.0.10:8080//example.com/a?x=1");
        assert!(location(&url, &url).is_err());
        assert!(location(&url, &url.join("//example.com").unwrap()).is_err());
        assert!(location(&url, &url.join("http://10.0.0.10:9090/").unwrap()).is_err());
        assert_eq!(
            location(&url, &url.join("/dir?q=1#abc").unwrap()).unwrap(),
            "/dir?q=1#abc"
        );
    }

    #[test]
    fn only_explicitly_public_static_assets_are_reusable() {
        let mut h = HeaderMap::new();
        let allowed = |h: &HeaderMap| browser_cache(&Method::GET, Code::OK, h).is_some();
        h.insert("content-type", "text/css".parse().unwrap());
        assert!(!allowed(&h));
        h.insert("cache-control", "Public, max-age=3600".parse().unwrap());
        h.append("cache-control", "immutable".parse().unwrap());
        for mime in [
            "text/css",
            "application/octet-stream",
            "font/woff2",
            "image/png",
            "text/javascript; charset=utf-8",
            "application/wasm",
        ] {
            h.insert("content-type", mime.parse().unwrap());
            assert!(allowed(&h));
        }
        assert!(browser_cache(&Method::HEAD, Code::OK, &h).is_some());
        assert!(browser_cache(&Method::POST, Code::OK, &h).is_none());
        assert!(browser_cache(&Method::GET, Code::FORBIDDEN, &h).is_none());
        for (name, value) in [
            ("vary", "Accept, Cookie"),
            ("vary", "*"),
            ("vary", "Authorization"),
            ("set-cookie", "sid=value"),
            ("content-disposition", "attachment"),
            ("cache-control", "private"),
            ("cache-control", "no-cache"),
            ("cache-control", "no-store"),
            ("cache-control", "max-age=0"),
        ] {
            let mut other = h.clone();
            other.append(name, value.parse().unwrap());
            assert!(!allowed(&other));
        }
        for mime in ["text/html", "application/json", "text/plain"] {
            h.insert("content-type", mime.parse().unwrap());
            assert!(!allowed(&h));
        }
    }

    #[tokio::test]
    async fn browser_can_revalidate_an_opaque_asset() {
        let ctx = AccountContext::builder(Account::new("test", "test".into()).unwrap())
            .device_name("test")
            .build()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint {
            addr: listener.local_addr().unwrap(),
            https: false,
        };
        let router = Router::new().route(
            "/asset",
            get(|req: Request| async move {
                let mut response = Response::new(Body::empty());
                if req.headers().contains_key("if-none-match") {
                    assert_eq!(req.headers()["if-none-match"], r#""v1""#);
                    assert_eq!(req.headers()["cache-control"], "no-cache");
                    *response.status_mut() = Code::NOT_MODIFIED;
                } else {
                    response
                        .headers_mut()
                        .insert("content-type", "application/octet-stream".parse().unwrap());
                    *response.body_mut() = Body::from("asset");
                }
                for (name, value) in [
                    ("etag", r#""v1""#),
                    ("cache-control", "public, max-age=31536000, immutable"),
                    ("vary", "Accept-Encoding"),
                    ("age", "90"),
                ] {
                    response.headers_mut().insert(name, value.parse().unwrap());
                }
                response
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for status in [Code::OK, Code::NOT_MODIFIED] {
            let mut req = Request::builder().uri("/asset");
            if status == Code::NOT_MODIFIED {
                req = req
                    .header("if-none-match", r#""v1""#)
                    .header("cache-control", "no-cache");
            }
            let res = send(&ctx, endpoint, true, req.body(Body::empty()).unwrap(), &[])
                .await
                .unwrap();
            assert_eq!(res.status(), status);
            assert_eq!(
                res.headers()["cache-control"],
                "private, max-age=31536000, immutable"
            );
            assert_eq!(res.headers()["age"], "90");
            assert_eq!(res.headers()["vary"], "Accept-Encoding");
            assert_eq!(res.headers()["etag"], r#""v1""#);
        }
        server.abort();
    }

    #[tokio::test]
    async fn direct_resource_is_streamed_without_credentials() {
        let ctx = AccountContext::builder(Account::new("test", "test".into()).unwrap())
            .device_name("test")
            .build()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint {
            addr: listener.local_addr().unwrap(),
            https: false,
        };
        let router = Router::new().route(
            "/img",
            get(|req: Request| async move {
                assert_eq!(req.uri().query(), Some("v=2"));
                for key in ["cookie", "authorization", "x-xjtu-atlas-secret"] {
                    assert!(!req.headers().contains_key(key));
                }
                (
                    [
                        ("content-type", "image/png"),
                        ("set-cookie", "sid=private"),
                        ("cache-control", "public, max-age=3600"),
                        ("x-token", "private"),
                    ],
                    vec![0u8, 255],
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let req = Request::builder()
            .uri("/img?v=2")
            .header("cookie", "secret")
            .header("authorization", "secret")
            .header("x-xjtu-atlas-secret", "secret")
            .body(Body::empty())
            .unwrap();
        let response = send(&ctx, endpoint, true, req, &[]).await.unwrap();
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        assert!(!response.headers().contains_key("set-cookie"));
        assert!(!response.headers().contains_key("x-token"));
        assert_eq!(
            &to_bytes(response.into_body(), LIMIT).await.unwrap()[..],
            &[0, 255]
        );
        assert_eq!(
            forward(
                &ctx,
                endpoint,
                &Selector::default(),
                Request::new(Body::empty()),
                &[],
                |_, _| {}
            )
            .await
            .unwrap_err(),
            ForwardError::gateway("上游地址或端口不在允许范围内")
        );
        server.abort();
    }
}
