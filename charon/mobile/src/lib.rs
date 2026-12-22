#![forbid(unsafe_code)]
//! One in-memory session per client. WebView calls run off the UI thread.
//! No JS bridge, system DNS changes or credential storage.
use std::{
    net::IpAddr,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use charon_core::atlas::{AtlasClient, Endpoint, Snapshot};
use charon_transport::Selector;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio::{runtime::Runtime, sync::RwLock, time::timeout};
use xjtu_login_core::{Account, AccountContext, Error};

const DIRECTORY: &str = "https://atlas.xjtu-launcher.cn";

static RT: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Tokio runtime")
});
static CURRENT: Mutex<(i64, Option<Arc<Session>>)> = Mutex::new((0, None));

struct Directory {
    updated: Instant,
    hosts: Vec<(Endpoint, String)>,
}

impl Directory {
    fn from_snapshot(snapshot: Snapshot) -> Self {
        let hosts = snapshot
            .services
            .into_iter()
            .filter_map(|(name, endpoints)| {
                let ep = endpoints.into_iter().find(|ep| {
                    matches!(ep.addr.ip(),IpAddr::V4(ip) if ip.octets()[0] == 10)
                        && ep.addr.port() != 0
                })?;
                Some((ep, format!("{name}.hub.xjtu.cn")))
            })
            .collect();
        Self {
            updated: Instant::now(),
            hosts,
        }
    }

    fn resolve(&self, host: &str) -> Option<Endpoint> {
        self.hosts
            .iter()
            .find(|(_, name)| name == host)
            .map(|(ep, _)| *ep)
    }

    async fn fetch(client: &AtlasClient) -> Option<Self> {
        client
            .fetch(None)
            .await
            .ok()
            .flatten()
            .map(Self::from_snapshot)
    }
}

struct Session {
    account: AccountContext,
    atlas: AtlasClient,
    directory: RwLock<Directory>,
    selector: Selector,
    active: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    fn close(&self) {
        if let Some(listener) = self.active.lock().unwrap().take() {
            listener.abort();
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

impl Session {
    async fn login(user: &str, password: String, device: String) -> Result<Self, &'static str> {
        let account = Account::new(user, password).map_err(|_| "请输入校园账号和密码")?;
        let ctx = AccountContext::builder(account)
            .device_name(device)
            .build()
            .map_err(|_| "无法初始化登录")?;
        ctx.login_webvpn().await.map_err(|e| match e {
            Error::Rejected => "请检查账号和密码",
            Error::CaptchaRequired => "学校要求图形验证码，请稍后再试",
            Error::MfaRequired => "学校要求二次验证，当前无法完成登录",
            Error::IdentityRequired => "学校要求选择身份，当前无法完成登录",
            _ => "无法登录，请检查网络后重试",
        })?;
        ctx.forget_password();
        let atlas = AtlasClient::new(DIRECTORY, "prod").map_err(|_| "无法初始化目录")?;
        let directory = Directory::fetch(&atlas)
            .await
            .ok_or("读取站点失败，请重试")?;
        Ok(Self {
            account: ctx,
            atlas,
            directory: RwLock::new(directory),
            selector: Selector::default(),
            active: Mutex::new(None),
        })
    }

    async fn open(self: &Arc<Self>, host: String, token: String) -> Option<u16> {
        if token.is_empty() {
            return None;
        }
        let mut dir = self.directory.write().await;
        if dir.updated.elapsed() >= Duration::from_secs(60) {
            *dir = Directory::fetch(&self.atlas).await?;
        }
        dir.resolve(&host)?;
        drop(dir);
        let socket = TcpListener::bind(("127.0.0.1", 0)).await.ok()?;
        let addr = socket.local_addr().ok()?;
        let gateway = Arc::new(Gateway {
            authority: addr.to_string(),
            cookie: format!("charon={token}"),
            host,
            session: Arc::downgrade(self),
        });
        let router = Router::new().fallback(move |req: Request| {
            let gateway = gateway.clone();
            async move { gateway.forward(req).await }
        });
        self.close();
        *self.active.lock().unwrap() = Some(tokio::spawn(async move {
            let _ = axum::serve(socket, router).await;
        }));
        Some(addr.port())
    }
}

// A socket on Android loopback is reachable by other apps. Bind it to one
// registered site, require a fresh HttpOnly cookie and reject cross-origin
// writes before translating the origin for the shared transport.
struct Gateway {
    authority: String,
    cookie: String,
    host: String,
    session: std::sync::Weak<Session>,
}

impl Gateway {
    fn authorize(&self, req: &mut Request) -> Result<(), StatusCode> {
        let uri = req.uri();
        if uri.authority().is_some() || uri.scheme().is_some() || !uri.path().starts_with('/') {
            return Err(StatusCode::BAD_REQUEST);
        }
        let write = !matches!(*req.method(), Method::GET | Method::HEAD);
        let headers = req.headers_mut();
        if !headers
            .get(header::HOST)
            .is_some_and(|h| h == self.authority.as_str())
            || !headers
                .get(header::COOKIE)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|s| s.split(';').any(|v| v.trim() == self.cookie))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if write {
            let origin = format!("http://{}", self.authority);
            if !headers
                .get(header::ORIGIN)
                .is_some_and(|value| value == origin.as_str())
            {
                return Err(StatusCode::FORBIDDEN);
            }
            headers.insert(
                header::ORIGIN,
                format!("https://{}", self.host)
                    .parse()
                    .map_err(|_| StatusCode::BAD_REQUEST)?,
            );
        }
        headers.remove(header::COOKIE);
        headers.insert(
            header::HOST,
            self.host.parse().map_err(|_| StatusCode::BAD_REQUEST)?,
        );
        Ok(())
    }

    async fn forward(&self, mut req: Request) -> Result<Response, StatusCode> {
        self.authorize(&mut req)?;
        let session = self.session.upgrade().ok_or(StatusCode::GONE)?;
        let dir = session.directory.read().await;
        let endpoint = dir.resolve(&self.host).ok_or(StatusCode::NOT_FOUND)?;
        let mut response = timeout(
            Duration::from_secs(55),
            charon_transport::forward(
                &session.account,
                endpoint,
                &session.selector,
                req,
                &dir.hosts,
                |_, _| {},
            ),
        )
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|err| err.status)?;
        response.headers_mut().insert(
            header::REFERRER_POLICY,
            header::HeaderValue::from_static("no-referrer"),
        );
        response.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("close"),
        );
        Ok(response)
    }
}

mod updates;
pub use updates::check_update;

pub fn reset(id: i64) {
    let previous = std::mem::replace(&mut *CURRENT.lock().unwrap(), (id, None));
    if let Some(session) = previous.1 {
        session.close();
    }
}

fn current_session(id: i64) -> Option<Arc<Session>> {
    let current = CURRENT.lock().ok()?;
    if current.0 != id {
        return None;
    }
    current.1.clone()
}

fn reply(result: Result<Vec<String>, &'static str>) -> String {
    match result {
        Ok(sites) => serde_json::json!({"sites":sites}),
        Err(error) => serde_json::json!({"error":error}),
    }
    .to_string()
}

impl Directory {
    fn names(&self) -> Vec<String> {
        self.hosts.iter().map(|(_, host)| host.clone()).collect()
    }
}

pub fn login(id: i64, user: &str, password: String, device: String) -> String {
    reply(RT.block_on(async {
        let session = Session::login(user, password, device).await?;
        let names = session.directory.read().await.names();
        let mut current = CURRENT.lock().unwrap();
        if current.0 != id {
            return Err("登录已取消");
        }
        current.1 = Some(Arc::new(session));
        Ok(names)
    }))
}

pub fn refresh(id: i64) -> String {
    reply(RT.block_on(async {
        let session = current_session(id).ok_or("请重新登录")?;
        let next = Directory::fetch(&session.atlas)
            .await
            .ok_or("刷新失败，已保留原站点")?;
        let names = next.names();
        *session.directory.write().await = next;
        Ok(names)
    }))
}

pub fn start_site(id: i64, host: String, token: String) -> i32 {
    current_session(id)
        .and_then(|session| RT.block_on(session.open(host, token)))
        .unwrap_or(0)
        .into()
}

pub fn stop_site(id: i64) {
    if let Some(session) = current_session(id) {
        session.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn gateway() -> Gateway {
        Gateway {
            authority: "127.0.0.1:12345".into(),
            cookie: "charon=random".into(),
            host: "openlife.hub.xjtu.cn".into(),
            session: std::sync::Weak::new(),
        }
    }

    fn request(method: Method) -> Request {
        Request::builder()
            .method(method)
            .uri("/api/saved")
            .header(header::HOST, "127.0.0.1:12345")
            .header(header::COOKIE, "other=value; charon=random")
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn only_registered_campus_endpoints() {
        let mut services = std::collections::BTreeMap::new();
        let endpoint = |addr: &str| Endpoint {
            addr: addr.parse().unwrap(),
            https: false,
        };
        services.insert("openlife".to_owned(), vec![endpoint("10.1.2.3:8080")]);
        services.insert("other".to_owned(), vec![endpoint("127.0.0.1:8080")]);
        let dir = Directory::from_snapshot(Snapshot {
            services,
            etag: None,
            direct: false,
            ttl: 60,
        });
        assert_eq!(
            dir.resolve("openlife.hub.xjtu.cn"),
            Some(endpoint("10.1.2.3:8080"))
        );
        assert_eq!(dir.resolve("other.hub.xjtu.cn"), None);
        assert_eq!(dir.resolve("openlife.hub.xjtu.cn.example"), None);
    }

    #[test]
    fn private_to_current_webview() {
        let mut req = request(Method::GET);
        gateway().authorize(&mut req).unwrap();
        assert!(!req.headers().contains_key(header::COOKIE));
        assert_eq!(req.headers()[header::HOST], "openlife.hub.xjtu.cn");
        for (key, value) in [
            (header::COOKIE, "charon=random-suffix"),
            (header::HOST, "localhost:12345"),
        ] {
            let mut req = request(Method::GET);
            req.headers_mut().insert(key, value.parse().unwrap());
            assert_eq!(gateway().authorize(&mut req), Err(StatusCode::FORBIDDEN));
        }
    }

    #[test]
    fn require_same_origin_before_translating_post() {
        let mut req = request(Method::POST);
        assert_eq!(gateway().authorize(&mut req), Err(StatusCode::FORBIDDEN));
        req.headers_mut()
            .insert(header::ORIGIN, "http://127.0.0.1:12346".parse().unwrap());
        assert_eq!(gateway().authorize(&mut req), Err(StatusCode::FORBIDDEN));
        req.headers_mut()
            .insert(header::ORIGIN, "http://127.0.0.1:12345".parse().unwrap());
        gateway().authorize(&mut req).unwrap();
        assert_eq!(
            req.headers()[header::ORIGIN],
            "https://openlife.hub.xjtu.cn"
        );
        assert!(!req.headers().contains_key(header::COOKIE));
    }
}
