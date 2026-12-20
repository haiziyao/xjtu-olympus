use super::*;
use crate::AccessMode::{Direct, WebVpn};
use axum::{
    Router,
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use tokio::{net::TcpListener, sync::Notify};

fn account(name: &str) -> Account {
    Account::new(name, "synthetic".into()).unwrap()
}

struct Site {
    base: String,
    arrived: Arc<Notify>,
    release: Arc<Notify>,
}

impl Site {
    async fn start() -> Self {
        let arrived = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (signal, wait) = (arrived.clone(), release.clone());
        let app = Router::new()
            .route(
                "/login",
                get(|| async {
                    [
                        (header::SET_COOKIE, "sid=alice; Path=/"),
                        (header::CONNECTION, "close"),
                    ]
                }),
            )
            .route(
                "/other",
                get(|| async {
                    [
                        (header::SET_COOKIE, "sid=bob; Path=/"),
                        (header::CONNECTION, "close"),
                    ]
                }),
            )
            .route(
                "/late",
                get(move || async move {
                    signal.notify_one();
                    wait.notified().await;
                    [
                        (header::SET_COOKIE, "sid=late; Path=/"),
                        (header::CONNECTION, "close"),
                    ]
                }),
            )
            .route(
                "/me",
                get(|headers: HeaderMap| async move {
                    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
                    let status = if cookie.is_some() {
                        StatusCode::OK
                    } else {
                        StatusCode::UNAUTHORIZED
                    };
                    (
                        status,
                        [(header::CONNECTION, "close")],
                        cookie.unwrap_or_default().to_owned(),
                    )
                }),
            )
            .route(
                "/ua",
                get(|headers: HeaderMap| async move {
                    (
                        [(header::CONNECTION, "close")],
                        headers[header::USER_AGENT].to_str().unwrap().to_owned(),
                    )
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            arrived,
            release,
        }
    }

    async fn send(&self, ctx: &AccountContext, mode: AccessMode, path: &str) -> reqwest::Response {
        let route = ctx.inner.sessions.current(mode);
        route
            .client
            .get(format!("{}{path}", self.base))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .unwrap()
    }

    async fn check(&self, ctx: &AccountContext, mode: AccessMode, expected: &str) {
        let response = self.send(ctx, mode, "/me").await;
        assert_eq!(
            response.status(),
            if expected.is_empty() {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::OK
            }
        );
        assert_eq!(response.text().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn clones_share_only_their_own_account_and_channel() {
    let site = Arc::new(Site::start().await);
    let ctx = AccountContext::new(account("alice")).unwrap();
    let clone = ctx.clone();
    site.check(&ctx, Direct, "").await;
    site.send(&ctx, Direct, "/login").await;
    let remote = site.clone();
    tokio::spawn(async move { remote.check(&clone, Direct, "sid=alice").await })
        .await
        .unwrap();
    site.check(&ctx, WebVpn, "").await;
    for name in ["alice", "bob"] {
        let isolated = AccountContext::new(account(name)).unwrap();
        site.check(&isolated, Direct, "").await;
    }
    site.send(&ctx, WebVpn, "/other").await;
    site.check(&ctx, WebVpn, "sid=bob").await;
    site.check(&ctx, Direct, "sid=alice").await;
    let pending = ctx
        .requester()
        .auto_login(false)
        .get(format!("{}/me", site.base));
    ctx.clone().clear_session(Direct).unwrap();
    let response = pending.send().await.unwrap();
    assert_eq!(response.extensions().get::<AccessMode>(), Some(&Direct));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    site.check(&ctx, WebVpn, "sid=bob").await;
}

#[tokio::test]
async fn late_response_updates_only_retired_session() {
    let site = Arc::new(Site::start().await);
    let ctx = AccountContext::new(account("alice")).unwrap();
    let old = ctx.inner.sessions.current(WebVpn);
    let (remote, clone) = (site.clone(), ctx.clone());
    let task = tokio::spawn(async move { remote.send(&clone, WebVpn, "/late").await });
    tokio::time::timeout(Duration::from_secs(3), site.arrived.notified())
        .await
        .unwrap();
    ctx.clear_session(WebVpn).unwrap();
    site.release.notify_one();
    assert!(task.await.unwrap().status().is_success());
    assert_eq!(
        old.client
            .get(format!("{}/me", site.base))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "sid=late"
    );
    site.check(&ctx, WebVpn, "").await;
}

#[tokio::test]
async fn forgetting_password_preserves_cookies_and_clearing_preserves_password() {
    let ctx = AccountContext::new(account("alice")).unwrap();
    let clone = ctx.clone();
    ctx.clear_session(WebVpn).unwrap();
    assert!(clone.inner.password.lock().unwrap().is_some());
    let site = Site::start().await;
    site.send(&ctx, Direct, "/login").await;
    clone.forget_password();
    ctx.forget_password();
    assert!(ctx.inner.password.lock().unwrap().is_none());
    site.check(&ctx, Direct, "sid=alice").await;
}

#[tokio::test]
async fn configuration_survives_replacement() {
    let site = Site::start().await;
    assert_eq!(DEFAULT_USER_AGENT, "xjtu-login-core");
    for ua in [DEFAULT_USER_AGENT, "Example/1.0"] {
        let ctx = if ua == DEFAULT_USER_AGENT {
            AccountContext::new(account("a"))
        } else {
            AccountContext::builder(account("a")).user_agent(ua).build()
        }
        .unwrap();
        for mode in [Direct, WebVpn] {
            ctx.clear_session(mode).unwrap();
            assert_eq!(site.send(&ctx, mode, "/ua").await.text().await.unwrap(), ua);
        }
    }
    for ua in ["  ", "bad\r\nvalue"] {
        assert!(matches!(
            AccountContext::builder(account("a")).user_agent(ua).build(),
            Err(ContextError::InvalidUserAgent)
        ));
    }
}

#[tokio::test]
async fn caller_controls_redirects_and_writes_are_not_replayed() {
    use axum::routing::post;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = Router::new().route(
        "/submit",
        post(move |uri: axum::http::Uri, body: String| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(uri.query(), Some("a=1&b=x%26y"));
            assert_eq!(body, "value=one+two");
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "/submit")],
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/submit?a=1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ctx = AccountContext::new(account("a")).unwrap();
    let result = ctx
        .requester()
        .post(target)
        .query(&[("b", "x&y")])
        .form(&[("value", "one two")])
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn custom_id_survives_clear_and_is_not_replaced() {
    let ctx = AccountContext::builder(account("a"))
        .visitor_id("fixed-device")
        .build()
        .unwrap();
    ctx.clear_session(Direct).unwrap();
    assert_eq!(ctx.clone().visitor_id(), "fixed-device");
    assert!(matches!(
        AccountContext::builder(account("a")).visitor_id("").build(),
        Err(ContextError::InvalidVisitorId)
    ));
}

#[test]
fn same_device_and_account_ignore_password_and_ua() {
    let a = AccountContext::builder(account("001"))
        .device_name("laptop")
        .build()
        .unwrap();
    let b = AccountContext::builder(Account::new(" 001 ", "changed".into()).unwrap())
        .device_name("Laptop")
        .user_agent("AnotherApp")
        .build()
        .unwrap();
    let other = AccountContext::builder(account("002"))
        .device_name("Laptop")
        .build()
        .unwrap();
    assert!(a.visitor_id() == b.visitor_id());
    assert!(a.visitor_id() != other.visitor_id());
    assert!(
        AccountContext::builder(account("001"))
            .device_name("")
            .build()
            .is_err()
    );
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn device_identity_survives_process_restart() {
    const CHILD: &str = "XJTU_CORE_SYNTHETIC_EXPECTED_ID";
    let ctx = AccountContext::new(account("synthetic-student")).unwrap();
    if let Ok(expected) = std::env::var(CHILD) {
        assert!(ctx.visitor_id() == expected);
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "context::tests::device_identity_survives_process_restart",
        ])
        .env(CHILD, ctx.visitor_id())
        .env("HOME", "/nonexistent/xjtu-login-core-test")
        .env("USERPROFILE", "/nonexistent/xjtu-login-core-test")
        .status()
        .unwrap();
    assert!(status.success());
}
