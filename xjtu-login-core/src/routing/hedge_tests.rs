use super::*;
use axum::{
    Router,
    http::{StatusCode, header::LOCATION},
    routing::any,
};
use tokio::time::{sleep, timeout};

pub(super) const ENTRY: &str = "http://rg.lib.xjtu.edu.cn:8086/seat/";
pub(super) const GATEWAY: &str = "https://webvpn.xjtu.edu.cn/login";

pub(super) async fn endpoint(ms: u64, status: StatusCode, location: &'static str) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let app = Router::new().route(
        "/",
        any(move || async move {
            sleep(Duration::from_millis(ms)).await;
            (status, [(LOCATION, location)])
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn paths(direct_ms: u64, gateway: &'static str) -> Fixture {
    Fixture {
        direct: endpoint(
            direct_ms,
            StatusCode::FOUND,
            "http://rg.lib.xjtu.edu.cn:8086/auth/login/",
        )
        .await,
        vpn: endpoint(10, StatusCode::FOUND, gateway).await,
        attempts: Default::default(),
        hits: Default::default(),
    }
}

#[tokio::test]
async fn concurrent_prewarm_is_anonymous_and_shared() {
    let ctx = context();
    ctx.forget_password();
    let mock = paths(20, GATEWAY).await;
    let targets = [RouteTarget::Library; 2];
    MOCK.scope(mock.clone(), async {
        let (one, two) = tokio::join!(ctx.prewarm(&targets), ctx.prewarm(&targets));
        for row in [one, two] {
            assert_eq!(row.len(), 2);
            assert!(row.iter().all(|(_, r)| matches!(r, Ok(Direct))));
        }
        assert_eq!(mock.counts(), [1, 0, 0]);
        let response = ctx.get(ENTRY).send().await.unwrap();
        assert_eq!(response.extensions().get::<AccessMode>(), Some(&Direct));
    })
    .await;
    assert_eq!(mock.counts(), [2, 0, 0]);
    assert_eq!(ctx.gateway_state(), crate::AuthState::Uninitialized);
}

#[tokio::test]
async fn slow_proxy_switches_once_and_warm_reads_skip_direct() {
    let ctx = context();
    let c = ctx.requester().auto_login(false);
    let mock = paths(5000, GATEWAY).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..20 {
        tasks.spawn(MOCK.scope(mock.clone(), c.get(ENTRY).send()));
    }
    timeout(CONNECT_LIMIT, async {
        while let Some(res) = tasks.join_next().await {
            let r = res.unwrap().unwrap();
            assert_eq!(r.extensions().get::<AccessMode>(), Some(&WebVpn));
        }
    })
    .await
    .unwrap();
    assert_eq!(mock.counts(), [1, 21, 0]);
    MOCK.scope(mock.clone(), c.get(ENTRY).send()).await.unwrap();
    assert_eq!(mock.counts(), [1, 22, 0]);
}

#[tokio::test]
async fn valid_direct_response_has_priority_and_bad_backup_never_wins() {
    for (delay, gateway) in [(550, GATEWAY), (900, "https://wrong.invalid/login")] {
        let mock = paths(delay, gateway).await;
        let c = context().requester().auto_login(false);
        let response = MOCK.scope(mock.clone(), c.get(ENTRY).send()).await.unwrap();
        assert_eq!(response.extensions().get::<AccessMode>(), Some(&Direct));
        assert_eq!(mock.counts(), [1, 1, 0]);
    }
}

#[tokio::test]
async fn slow_mutations_explicit_direct_and_fast_502_never_hedge() {
    let c = context().requester().auto_login(false);
    let mock = paths(900, GATEWAY).await;
    let mut tasks = tokio::task::JoinSet::new();
    for req in [
        c.post(ENTRY),
        c.get(format!("{ENTRY}?kid=1")),
        c.get("http://rg.lib.xjtu.edu.cn:8086/my/?cancel=1"),
        c.clone().direct().get(ENTRY),
    ] {
        tasks.spawn(MOCK.scope(mock.clone(), req.send()));
    }
    while let Some(res) = tasks.join_next().await {
        assert!(res.unwrap().is_ok());
    }
    assert_eq!(mock.counts(), [4, 0, 0]);
    let mut bad = paths(0, GATEWAY).await;
    bad.direct = endpoint(0, StatusCode::BAD_GATEWAY, "/").await;
    let r = MOCK.scope(bad.clone(), c.get(ENTRY).send()).await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(bad.counts(), [1, 0, 0]);
}

#[tokio::test]
async fn stale_vpn_serves_while_one_background_check_restores_direct() {
    let ctx = context();
    let c = ctx.requester().auto_login(false);
    let mock = paths(180, GATEWAY).await;
    let slot = ctx.routes().slot(&Url::parse(ENTRY).unwrap());
    *slot.preference.lock().unwrap() = Some((Instant::now() - TTL, WebVpn));
    MOCK.scope(mock.clone(), async {
        let (a, b) = tokio::join!(c.get(ENTRY).send(), c.get(ENTRY).send());
        for res in [a, b] {
            assert_eq!(res.unwrap().extensions().get::<AccessMode>(), Some(&WebVpn));
        }
        let _done = timeout(CONNECT_LIMIT, slot.cold.lock()).await.unwrap();
        assert_eq!(c.mode_for(ENTRY).await.unwrap(), Direct);
    })
    .await;
    assert_eq!(mock.counts(), [1, 2, 0]);
}

#[tokio::test]
async fn prewarm_returns_vpn_hint_not_an_authenticated_session() {
    let ctx = context();
    let mock = paths(5000, GATEWAY).await;
    let result = MOCK
        .scope(mock.clone(), ctx.prewarm(&[RouteTarget::Library]))
        .await;
    assert!(matches!(result[0].1, Ok(WebVpn)));
    assert_eq!(ctx.gateway_state(), crate::AuthState::Uninitialized);
    assert_eq!(mock.counts(), [1, 1, 0]);
    assert_eq!(ctx.requester().mode_for(ENTRY).await.unwrap(), WebVpn);
}

#[tokio::test]
async fn warm_direct_requests_share_one_gateway_check() {
    let ctx = context();
    let c = ctx.requester().auto_login(false);
    let slot = ctx.routes().slot(&Url::parse(ENTRY).unwrap());
    *slot.preference.lock().unwrap() = Some((Instant::now(), Direct));
    let mock = paths(5000, GATEWAY).await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..10 {
        tasks.spawn(MOCK.scope(mock.clone(), c.get(ENTRY).send()));
    }
    while let Some(res) = tasks.join_next().await {
        assert_eq!(
            res.unwrap().unwrap().extensions().get::<AccessMode>(),
            Some(&WebVpn)
        );
    }
    assert_eq!(mock.counts(), [10, 11, 0]);
}

#[tokio::test]
async fn evaluation_requires_its_own_cas_origin() {
    for (location, expected) in [
        ("https://cas.xjtu.edu.cn/login", true),
        ("https://wrong.invalid/login", false),
    ] {
        let mut mock = paths(0, GATEWAY).await;
        mock.direct = endpoint(0, StatusCode::FOUND, location).await;
        let rows = MOCK
            .scope(mock.clone(), context().prewarm(&[RouteTarget::Evaluation]))
            .await;
        assert_eq!(matches!(rows[0].1, Ok(Direct)), expected);
        assert_eq!(mock.counts(), [1, 0, 0]);
    }
}
