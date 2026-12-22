use super::*;
use crate::{Account, SsoSite};
use AccessMode::{Direct, WebVpn};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const TARGET: &str = "https://bk-kq.xjtu.edu.cn/sa/test";
fn context() -> AccountContext {
    AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
        .visitor_id("test")
        .build()
        .unwrap()
}

#[derive(Clone)]
pub(crate) struct Fixture {
    direct: Url,
    vpn: Url,
    attempts: Arc<[AtomicUsize; 2]>,
    hits: Arc<AtomicUsize>,
}

tokio::task_local! { pub(crate) static MOCK: Fixture; }

// 注入到逻辑地址识别、通道选择与 URL 变换之后，保留 reqwest 的真实连接及解析行为。
pub(super) fn loopback(mode: AccessMode, request: RequestBuilder) -> RequestBuilder {
    benchmark::record_attempt(mode);
    let Ok(target) = MOCK.try_with(|mock| {
        mock.attempts[usize::from(mode == WebVpn)].fetch_add(1, Relaxed);
        if mode == Direct {
            mock.direct.clone()
        } else {
            mock.vpn.clone()
        }
    }) else {
        return request;
    };
    let (client, req) = request.build_split();
    let mut req = req.unwrap();
    *req.url_mut() = target;
    RequestBuilder::from_parts(client, req)
}

impl Fixture {
    pub(crate) async fn new(offsite: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let vpn = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let direct = if offsite {
            let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
            Url::parse(&format!("http://{}/", unused.local_addr().unwrap())).unwrap()
        } else {
            vpn.clone()
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = axum::Router::new().route(
            "/",
            axum::routing::any(move || async move {
                counter.fetch_add(1, Relaxed);
                "{\"ok\":true}"
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            direct,
            vpn,
            attempts: Default::default(),
            hits,
        }
    }
    pub(crate) fn counts(&self) -> [usize; 3] {
        [
            self.attempts[0].load(Relaxed),
            self.attempts[1].load(Relaxed),
            self.hits.load(Relaxed),
        ]
    }
    async fn raw(response: &'static [u8]) -> Self {
        let mut fixture = Self::new(false).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        fixture.direct =
            Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0; 4096];
                let mut used = 0;
                while used < buf.len() && !buf[..used].windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut buf[used..]).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    used += n;
                }
                stream.write_all(response).await.unwrap();
            }
        });
        fixture
    }
}

#[tokio::test]
async fn folded_csp_in_real_cas_entry_is_accepted_without_probe() {
    let fixture = Fixture::raw(b"HTTP/1.1 302 Found\r\nLocation: https://bk-kq.xjtu.edu.cn/cas/callback?ticket=sample&loginRequestId=sample\r\nContent-Security-Policy: default-src 'self';\r\n img-src 'self'\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    let ctx = context();
    ctx.forget_password();
    for policy in [AccessPolicy::Direct, AccessPolicy::Auto] {
        let grant = MOCK
            .scope(
                fixture.clone(),
                ctx.site_login(policy, SsoSite::Undergraduate),
            )
            .await
            .unwrap();
        assert_eq!(grant.mode, Direct);
    }
    assert_eq!(fixture.counts(), [2, 0, 0]);
}

#[tokio::test]
async fn protocol_errors_and_http_denials_never_switch() {
    for raw in [
        b"not HTTP\r\n\r\n".as_slice(),
        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
    ] {
        let f = Fixture::raw(raw).await;
        let req = context().requester().auto_login(false).get(TARGET);
        assert!(MOCK.scope(f.clone(), req.send_json()).await.is_err());
        assert_eq!(f.counts(), [1, 0, 0]);
    }
}

#[tokio::test]
async fn direct_failure_does_not_replay_writes_or_override_manual_mode() {
    let f = Fixture::new(true).await;
    let c = context().requester().auto_login(false);
    for req in [
        c.post(TARGET),
        c.get(TARGET).body(vec![1]),
        c.clone().direct().get(TARGET),
    ] {
        assert!(MOCK.scope(f.clone(), req.send()).await.is_err());
    }
    assert_eq!(f.counts(), [3, 0, 0]);
}

#[tokio::test]
async fn switch_out_and_back_with_and_without_notification() {
    let ctx = context();
    let client = ctx.requester().auto_login(false);
    let local = Fixture::new(false).await;
    let away = Fixture::new(true).await;
    let read = |fixture: Fixture| {
        let get = client.get(TARGET);
        async move {
            let response = MOCK.scope(fixture, get.send()).await.unwrap();
            *response.extensions().get::<AccessMode>().unwrap()
        }
    };
    assert_eq!(read(local.clone()).await, Direct);
    assert_eq!(read(away.clone()).await, WebVpn);
    assert_eq!(read(away.clone()).await, WebVpn);
    assert_eq!(away.counts(), [1, 2, 2]);
    // 用户回到校园网但网关仍可达：偏好保留到换网通知或 TTL 到期。
    assert_eq!(read(local.clone()).await, WebVpn);
    ctx.clear_route_preferences();
    assert_eq!(read(local.clone()).await, Direct);
    assert_eq!(local.counts(), [2, 1, 3]);
}

#[tokio::test]
async fn concurrent_fallback_is_per_origin_and_network_generation() {
    let ctx = context();
    let c = ctx.requester().auto_login(false);
    for n in [1, 5, 20, 100] {
        ctx.clear_route_preferences();
        let f = Fixture::new(true).await;
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..n {
            tasks.spawn(MOCK.scope(f.clone(), c.get(TARGET).send()));
        }
        while let Some(result) = tasks.join_next().await {
            assert_eq!(
                result.unwrap().unwrap().extensions().get::<AccessMode>(),
                Some(&WebVpn)
            );
        }
        assert_eq!(f.counts(), [1, n, n]);
        assert_eq!(c.mode_for(TARGET).await.unwrap(), WebVpn);
        assert_eq!(
            c.mode_for(SsoSite::Postgraduate.entry_url()).await.unwrap(),
            Direct
        );
        assert_eq!(
            context().requester().mode_for(TARGET).await.unwrap(),
            Direct
        );
    }
    let url = Url::parse(TARGET).unwrap();
    let slot = ctx.routes().slot(&url);
    *slot.preference.lock().unwrap() = Some((Instant::now() - MAX_AGE, WebVpn));
    assert_eq!(c.mode_for(TARGET).await.unwrap(), Direct);
    let mut pending = AccessPolicy::Auto.start(&ctx, &url).await;
    ctx.clear_route_preferences();
    pending.mode = WebVpn;
    let f = Fixture::new(false).await;
    pending
        .send(reqwest::Client::new().get(f.vpn), false)
        .await
        .unwrap();
    assert_eq!(c.mode_for(TARGET).await.unwrap(), Direct);
}

struct Resolver(bool);
impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        if self.0 {
            Box::pin(std::future::pending())
        } else {
            Box::pin(async { Err(io::Error::other("synthetic lookup failure").into()) })
        }
    }
}

#[tokio::test]
async fn only_connection_timeouts_allow_fallback() {
    for hang in [false, true] {
        let client = reqwest::Client::builder()
            .no_proxy()
            .dns_resolver(Arc::new(Resolver(hang)))
            .connect_timeout(Duration::from_millis(25))
            .build()
            .unwrap();
        let err = client
            .get("http://routing.invalid")
            .send()
            .await
            .unwrap_err();
        assert!(unavailable(&err), "{err:?}");
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await
    });
    let err = client
        .get(url)
        .timeout(Duration::from_millis(50))
        .send()
        .await
        .unwrap_err();
    server.abort();
    assert!(err.is_timeout() && !unavailable(&err));
}

#[tokio::test]
async fn cancelled_leader_does_not_block_future_selection() {
    let ctx = context();
    let url = Url::parse(TARGET).unwrap();
    let leader = AccessPolicy::Auto.start(&ctx, &url).await;
    let waiting = AccessPolicy::Auto.start(&ctx, &url);
    tokio::pin!(waiting);
    tokio::select! {biased; _=&mut waiting=>panic!("cold requests must coalesce"),_=tokio::task::yield_now()=>()}
    drop(leader);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .mode,
        Direct
    );
}

#[path = "benchmark.rs"]
mod benchmark;
#[path = "hedge_tests.rs"]
mod hedge_tests;
