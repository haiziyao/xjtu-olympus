#![cfg(feature = "proxy")]

use axum::{
    Router,
    body::Bytes,
    http::{StatusCode, Uri, header},
    routing::{get, post},
};
use charon_core::{WebProxy, WebZone, WebZones};
use reqwest::{Client, redirect::Policy};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::net::TcpListener;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn zones() -> WebZones {
    WebZones::new([
        WebZone::new("hub.test", LOCAL, ["openlife"]).unwrap(),
        WebZone::new("lab.test", LOCAL, ["openlife"]).unwrap(),
    ])
    .unwrap()
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}

async fn serve(router: Router) -> SocketAddr {
    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn full_host_selects_the_upstream_and_preserves_the_request_target() {
    let hub = serve(
        Router::new()
            .fallback(|uri: Uri| async move { format!("hub {}", uri.path_and_query().unwrap()) }),
    )
    .await;
    let lab = serve(
        Router::new()
            .fallback(|uri: Uri| async move { format!("lab {}", uri.path_and_query().unwrap()) }),
    )
    .await;
    let proxy = WebProxy::new(
        zones(),
        [
            ("openlife.hub.test".into(), hub),
            ("openlife.lab.test".into(), lab),
        ],
    )
    .unwrap();
    let addr = serve(proxy.router()).await;
    let browser = client();
    let path = "/assets/a%2Fb.js?q=1&q=2&token=a%2Bb";
    for (host, site) in [
        ("OpenLife.HUB.test:443", "hub"),
        ("openlife.lab.test", "lab"),
    ] {
        let response = browser
            .get(format!("http://{addr}{path}"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), format!("{site} {path}"));
    }
}

#[tokio::test]
async fn proxy_passes_relative_redirect_and_binary_post_without_replay() {
    let writes = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&writes);
    let upstream = serve(
        Router::new()
            .route(
                "/",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/home?x=1")]) }),
            )
            .route(
                "/upload",
                post(move |body: Bytes| async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::CREATED, body)
                }),
            ),
    )
    .await;
    let host = "openlife.hub.test";
    let proxy = WebProxy::new(zones(), [(host.into(), upstream)]).unwrap();
    let addr = serve(proxy.router()).await;
    let browser = client();
    let redirect = browser
        .get(format!("http://{addr}/"))
        .header(header::HOST, host)
        .send()
        .await
        .unwrap();
    assert_eq!(redirect.status(), StatusCode::FOUND);
    assert_eq!(redirect.headers()[header::LOCATION], "/home?x=1");

    let binary = vec![0, 255, 128, 1, 42];
    let response = browser
        .post(format!("http://{addr}/upload"))
        .header(header::HOST, host)
        .body(binary.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.bytes().await.unwrap().as_ref(), binary.as_slice());
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unknown_or_unmapped_host_never_falls_back_to_a_path_prefix() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let upstream = serve(Router::new().fallback(move || async move {
        seen.fetch_add(1, Ordering::SeqCst);
        "unexpected"
    }))
    .await;
    let proxy = WebProxy::new(zones(), [("openlife.hub.test".into(), upstream)]).unwrap();
    let addr = serve(proxy.router()).await;
    let browser = client();
    for host in [
        "unknown.hub.test",
        "openlife.lab.test",
        "openlife.hub.test.example",
    ] {
        let response = browser
            .get(format!("http://{addr}/openlife/home"))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST, "{host}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn rejects_invalid_route_tables_before_listening() {
    let target = SocketAddr::from((LOCAL, 8080));
    for (host, addr) in [
        ("unknown.hub.test", target),
        ("openlife.external.test", target),
        ("openlife.hub.test", SocketAddr::from((LOCAL, 0))),
        (
            "openlife.hub.test",
            SocketAddr::from(([192, 0, 2, 1], 8080)),
        ),
    ] {
        assert!(WebProxy::new(zones(), [(host.into(), addr)]).is_err());
    }
    assert!(
        WebProxy::new(
            zones(),
            [
                ("openlife.hub.test".into(), target),
                ("OPENLIFE.HUB.TEST.".into(), target),
            ]
        )
        .is_err()
    );
}

#[tokio::test]
async fn dynamic_forwarder_receives_only_registered_sanitized_requests() {
    use axum::response::IntoResponse;

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let proxy = WebProxy::with_forwarder(zones(), move |name, req| {
        seen.fetch_add(1, Ordering::SeqCst);
        async move {
            assert_eq!(name, "openlife.hub.test");
            assert_eq!(req.uri(), "/path?x=2");
            assert_eq!(req.headers()["x-forwarded-proto"], "http");
            assert_eq!(req.headers()["x-charon-hop"], "1");
            assert!(!req.headers().contains_key("x-request-hop"));
            assert!(!req.headers().contains_key("x-forwarded-for"));
            Ok((
                [
                    ("connection", "x-response-hop"),
                    ("x-response-hop", "removed"),
                    ("x-retained", "present"),
                ],
                req.into_body(),
            )
                .into_response())
        }
    });
    let addr = serve(proxy.router()).await;
    let browser = client();
    let send = |host| {
        browser
            .post(format!("http://{addr}/path?x=2"))
            .header(header::HOST, host)
    };
    for host in ["unknown.hub.test", "openlife.hub.test.example"] {
        let res = send(host).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::MISDIRECTED_REQUEST);
    }
    let host = "OpenLife.HUB.test.:443";
    let res = send(host).header("x-charon-hop", "1").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::LOOP_DETECTED);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let res = send(host)
        .header("x-forwarded-for", "spoof")
        .header("connection", "x-request-hop")
        .header("x-request-hop", "removed")
        .body("echo")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-retained"], "present");
    assert!(!res.headers().contains_key("x-response-hop"));
    assert_eq!(res.text().await.unwrap(), "echo");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
