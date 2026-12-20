#![cfg(feature = "dns-server")]

use charon_core::{DnsResponder, DnsServer, WebZones};
use std::{future, io, net::Ipv4Addr, time::Duration};
use tokio::{sync::oneshot, time::timeout};

fn responder() -> DnsResponder {
    DnsResponder::new(WebZones::new([]).unwrap(), 0)
}

#[tokio::test]
async fn bind_holds_the_port_until_shutdown_and_never_falls_back() {
    let server = DnsServer::bind(0, responder()).await.unwrap();
    let address = server.local_addr();
    assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(address.port(), 0);
    let collision = DnsServer::bind(address.port(), responder()).await;
    assert!(matches!(collision, Err(e) if e.kind() == io::ErrorKind::AddrInUse));

    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async move {
        let _ = stopped.await;
    }));
    tokio::task::yield_now().await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let next = DnsServer::bind(address.port(), responder()).await.unwrap();
    assert_eq!(next.local_addr(), address);
}

#[tokio::test]
async fn aborting_the_task_does_not_leave_a_background_listener() {
    let server = DnsServer::bind(0, responder()).await.unwrap();
    let port = server.local_addr().port();
    let task = tokio::spawn(server.serve_until(future::pending()));
    tokio::task::yield_now().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(DnsServer::bind(port, responder()).await.is_ok());
}
