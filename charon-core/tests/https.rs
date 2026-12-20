#![cfg(feature = "https")]

use axum::Router;
use charon_core::{WebProxy, WebZone, WebZones, serve_https};
use rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer};
use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};
use tokio_rustls::TlsConnector;

const WEB: &str = "web.lab.test";
const API: &str = "api.lab.test";
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn tls_pair() -> (Arc<ServerConfig>, TlsConnector) {
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed([WEB.into(), API.into()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    #[allow(deprecated, reason = "回环测试使用当前 crate 的 ring 后端")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into(),
        )
        .unwrap();
    let client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), TlsConnector::from(Arc::new(client)))
}

#[tokio::test]
async fn tls_sni_must_match_host_even_for_two_registered_services() {
    let upstream = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let addr = upstream.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(upstream, Router::new().fallback(|| async { "ok" }))
            .await
            .unwrap();
    });
    let zones = WebZones::new([WebZone::new("lab.test", LOCAL, ["web", "api"]).unwrap()]).unwrap();
    let proxy = WebProxy::new(zones, [(WEB.into(), addr), (API.into(), addr)]).unwrap();
    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let entry = listener.local_addr().unwrap();
    let (config, client) = tls_pair();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(serve_https(listener, proxy.router(), config, async {
        stopped.await.unwrap()
    }));
    for (host, expected) in [(WEB, 200), (API, 421)] {
        let status = timeout(Duration::from_secs(3), async {
            let tcp = TcpStream::connect(entry).await.unwrap();
            let mut tls = client.connect(WEB.try_into().unwrap(), tcp).await.unwrap();
            let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            tls.write_all(request.as_bytes()).await.unwrap();
            let mut line = String::new();
            BufReader::new(tls).read_line(&mut line).await.unwrap();
            line
        })
        .await
        .unwrap();
        assert!(
            status.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{host}: {status}"
        );
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
