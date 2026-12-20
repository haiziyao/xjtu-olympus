use std::{
    collections::BTreeMap, future::Future, io, net::SocketAddr, pin::Pin, sync::Arc, time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Version, header},
    response::Response,
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, time::timeout};

use crate::{Lookup, WebZones};

#[derive(Clone)]
pub(crate) struct TlsName(pub String);

type ForwardResult = Result<Response, StatusCode>;
type ForwardFuture = Pin<Box<dyn Future<Output = ForwardResult> + Send>>;

/// 按已登记的完整服务域名转发 HTTP 请求。
pub struct WebProxy {
    zones: Box<dyn Fn() -> Arc<WebZones> + Send + Sync>,
    handler: Box<dyn Fn(String, Request) -> ForwardFuture + Send + Sync>,
}

fn canonical(host: &str) -> String {
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}

impl WebProxy {
    /// 创建独立路由快照，输入为完整主机名与本地上游监听地址。
    ///
    /// # Errors
    /// 域名未在对应的私有域注册、路由重复、地址非回环或端口为零时拒绝整份配置。
    pub fn new(
        zones: WebZones,
        routes: impl IntoIterator<Item = (String, SocketAddr)>,
    ) -> io::Result<Self> {
        let mut table = BTreeMap::new();
        for (name, addr) in routes {
            if !matches!(zones.lookup(&name), Lookup::Web { .. }) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "服务域名未注册",
                ));
            }
            if !addr.ip().is_loopback() || addr.port() == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "上游必须使用回环地址和非零端口",
                ));
            }
            if table.insert(canonical(&name), addr).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "重复的服务域名",
                ));
            }
        }
        Ok(Self::with_forwarder(zones, move |name, req| {
            let addr = table.get(&name).copied();
            async move {
                let addr = addr.ok_or(StatusCode::MISDIRECTED_REQUEST)?;
                forward_local(addr, req).await
            }
        }))
    }

    /// 将已校验的请求交给异步处理器，供调用方动态选择上游。
    ///
    /// 仅在完整域名已注册、Host 合法且与已提供的 SNI 一致时调用一次。
    /// 第一个参数为小写、不带端口和末尾点的完整域名。请求和响应均会剥离逐跳头。
    /// 处理器负责限制上游地址、设置超时并隔离凭据，不应直接连接请求头指定的地址。
    pub fn with_forwarder<F, Fut>(zones: WebZones, handler: F) -> Self
    where
        F: Fn(String, Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, StatusCode>> + Send + 'static,
    {
        let zones = Arc::new(zones);
        Self::with_live_forwarder(move || zones.clone(), handler)
    }

    /// 每次请求重新获取已注册域名，包括来自同一条持久连接的请求。
    /// 处理器仍须验证上游地址，并拒绝已失效的路由。
    pub fn with_live_forwarder<F, Fut>(
        zones: impl Fn() -> Arc<WebZones> + Send + Sync + 'static,
        handler: F,
    ) -> Self
    where
        F: Fn(String, Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, StatusCode>> + Send + 'static,
    {
        Self {
            zones: Box::new(zones),
            handler: Box::new(move |host, req| Box::pin(handler(host, req))),
        }
    }

    /// 构建 HTTP 路由。调用方负责绑定本地入口及管理关闭信号。
    pub fn router(self) -> Router {
        Router::new().fallback(forward).with_state(Arc::new(self))
    }
}

fn host_name(value: &HeaderValue) -> Option<String> {
    let authority = value.to_str().ok()?;
    let host = match authority.split_once(':') {
        Some((host, port)) => {
            if !port.bytes().all(|c| c.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
                return None;
            }
            host
        }
        None => authority,
    };
    let name = canonical(host);
    if name.len() > 253
        || name.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    Some(name)
}

// Connection 可以声明任意逐跳字段。请求与响应在各自的新连接中重新生成分帧信息。
fn strip_hop_headers(headers: &mut HeaderMap) -> Result<(), ()> {
    let mut remove = Vec::new();
    for value in headers.get_all(header::CONNECTION) {
        for token in value
            .to_str()
            .map_err(|_| ())?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            remove.push(HeaderName::from_bytes(token.as_bytes()).map_err(|_| ())?);
        }
    }
    for name in remove {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
    Ok(())
}

async fn forward(
    State(proxy): State<Arc<WebProxy>>,
    mut req: Request,
) -> Result<Response, StatusCode> {
    use StatusCode as Code;
    if req.method() == Method::CONNECT {
        return Err(Code::METHOD_NOT_ALLOWED);
    }
    if req.uri().authority().is_some()
        || req.uri().scheme().is_some()
        || !req.uri().path().starts_with('/')
    {
        return Err(Code::BAD_REQUEST);
    }
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let host = hosts.next().ok_or(Code::BAD_REQUEST)?.clone();
    if hosts.next().is_some() {
        return Err(Code::BAD_REQUEST);
    }
    let name = host_name(&host).ok_or(Code::BAD_REQUEST)?;
    if !matches!((proxy.zones)().lookup(&name), Lookup::Web { .. }) {
        return Err(Code::MISDIRECTED_REQUEST);
    }
    let scheme = match req.extensions().get::<TlsName>() {
        Some(sni) if canonical(&sni.0) != name => return Err(Code::MISDIRECTED_REQUEST),
        Some(_) => "https",
        None => "http",
    };
    let headers = req.headers_mut();
    // 防止配置误将本地监听器本身指定为上游。
    if headers.contains_key("x-charon-hop") {
        return Err(Code::LOOP_DETECTED);
    }
    strip_hop_headers(headers).map_err(|_| Code::BAD_REQUEST)?;
    let forwarded: Vec<_> = headers
        .keys()
        .filter(|h| h.as_str().starts_with("x-forwarded-"))
        .cloned()
        .collect();
    for name in forwarded {
        headers.remove(name);
    }
    headers.remove(header::FORWARDED);
    headers.remove("x-real-ip");
    headers.insert(header::HOST, host.clone());
    headers.insert("x-forwarded-host", host);
    headers.insert("x-forwarded-proto", HeaderValue::from_static(scheme));
    headers.insert("x-charon-hop", HeaderValue::from_static("1"));
    *req.version_mut() = Version::HTTP_11;
    req.extensions_mut().clear();

    let mut response = (proxy.handler)(name, req).await?;
    strip_hop_headers(response.headers_mut()).map_err(|_| Code::BAD_GATEWAY)?;
    Ok(response)
}

async fn forward_local(addr: SocketAddr, req: Request) -> ForwardResult {
    use StatusCode as Code;
    // 一次请求只发送一次。上游重定向由浏览器处理，响应体按需流式读取。
    let response = timeout(Duration::from_secs(15), async {
        let socket = TcpStream::connect(addr)
            .await
            .map_err(|_| Code::BAD_GATEWAY)?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| Code::BAD_GATEWAY)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        sender
            .send_request(req)
            .await
            .map_err(|_| Code::BAD_GATEWAY)
    })
    .await
    .map_err(|_| Code::GATEWAY_TIMEOUT)??;
    Ok(response.map(Body::new))
}
