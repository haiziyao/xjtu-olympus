//! 本机模拟 Atlas 与两个 Web 服务，使用临时端口，不依赖系统 DNS 或特权。
use axum::{Json, Router, extract::Query, routing::get};
use charon::{
    AtlasSyncer, CharonClient, CharonConfig, DynamicDnsRegistry, PrivateDnsServer,
    build_ferry_router,
};
use hickory_proto::{
    op::{Message, Query as DnsQuery, ResponseCode},
    rr::{Name, RData, RecordType},
    serialize::binary::{BinDecodable, BinEncodable},
};
use serde_json::json;
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::watch,
    time::timeout,
};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

async fn serve(router: Router) -> SocketAddr {
    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

async fn lookup(addr: SocketAddr, host: &str) -> Message {
    let socket = UdpSocket::bind((LOCAL, 0)).await.unwrap();
    socket.connect(addr).await.unwrap();
    let mut query = Message::new();
    query.add_query(DnsQuery::query(
        Name::from_ascii(host).unwrap(),
        RecordType::A,
    ));
    socket.send(&query.to_bytes().unwrap()).await.unwrap();
    let mut buf = [0; 1024];
    let size = timeout(Duration::from_secs(2), socket.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    Message::from_bytes(&buf[..size]).unwrap()
}

#[tokio::test]
async fn atlas_dns_and_host_routing_share_one_local_listener() {
    let web = serve(
        Router::new()
            .route("/", get(|| async { "<script src='/app.js'></script>" }))
            .route("/app.js", get(|| async { "site script" })),
    )
    .await;
    let api = serve(Router::new().route("/app.js", get(|| async { "api response" }))).await;
    let (change, state) = watch::channel(0u8);
    let nodes = get(move || {
        let revision = *state.borrow();
        async move {
            if revision == 1 {
                return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
            }
            Ok(Json(json!({
                "revision":revision,"request_advice":"direct","ttl":30,
                "nodes":[{"node_id":"edge","group":"lab","campus_ip":LOCAL,"last_seen_secs_ago":0,
                "services":[
                    {"service_name":"web","protocol":"http","healthy":revision==0,"port":web.port()},
                    {"service_name":"api","protocol":"http","healthy":true,"port":api.port()}
                ]}]
            })))
        }
    });
    let route = get(move |Query(q): Query<proto::RouteQuery>| async move {
        let target = match q.service.as_str() {
            "web" => web,
            "api" => api,
            _ => panic!("unexpected service"),
        };
        Json(
            json!({"service_name":q.service,"group":"lab","client_ip":LOCAL,"request_advice":"direct",
                "instances":[{"node_id":"edge","protocol":"http","host":LOCAL,"port":target.port()}]}),
        )
    });
    let atlas = serve(
        Router::new()
            .route(proto::PATH_NODES, nodes)
            .route(proto::PATH_ROUTE, route),
    )
    .await;
    let mut cfg = CharonConfig::default()
        .with_atlas_url(format!("http://{atlas}"))
        .with_group("lab");
    cfg.webvpn_origin = cfg.atlas_url.clone();
    let client = CharonClient::new(cfg).unwrap();
    let reg = DynamicDnsRegistry::new("lab.test", LOCAL, Duration::from_secs(60));
    reg.set_ferry_mode(LOCAL, true).await;
    let sync = AtlasSyncer::new(client.clone(), reg.clone(), Duration::from_secs(60));
    assert!(sync.sync_once(true).await);
    let socket = UdpSocket::bind((LOCAL, 0)).await.unwrap();
    let dns = socket.local_addr().unwrap();
    let server = PrivateDnsServer::new(dns, 15, reg.clone(), client.clone());
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(server.run_with_socket(socket, rx));
    let ferry = serve(build_ferry_router(client, reg)).await;
    let mut browser = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3));
    for host in ["web.lab.test", "api.lab.test"] {
        let response = lookup(dns, host).await;
        assert_eq!(response.answers().len(), 1);
        let RData::A(ip) = response.answers()[0].data() else {
            panic!("expected IPv4")
        };
        assert_eq!(ip.0, LOCAL);
        // 仅在测试客户端将标准 HTTP 入口指到临时监听端口。
        browser = browser.resolve(host, SocketAddr::from((ip.0, ferry.port())));
    }
    let browser = browser.build().unwrap();
    for (url, body) in [
        ("http://web.lab.test/", "<script src='/app.js'></script>"),
        ("http://web.lab.test/app.js", "site script"),
        ("http://api.lab.test/app.js", "api response"),
    ] {
        let response = browser.get(url).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), body);
    }
    change.send(1).unwrap();
    assert!(!sync.sync_once(true).await);
    assert_eq!(lookup(dns, "web.lab.test").await.answers().len(), 1);
    change.send(2).unwrap();
    assert!(sync.sync_once(true).await);
    assert_eq!(
        lookup(dns, "web.lab.test").await.response_code(),
        ResponseCode::NXDomain
    );
    assert_eq!(lookup(dns, "api.lab.test").await.answers().len(), 1);
    // 浏览器保留旧地址时，路径中的 api 不能触发对 api 服务的访问。
    assert_eq!(
        browser
            .get("http://web.lab.test/api/app.js")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    stop.send(true).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn unreachable_upstream_returns_bad_gateway_without_stopping_ferry() {
    // 只绑定不监听，确保直连和模拟 WebVPN 都无法连接，也不会误连其他进程。
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(SocketAddr::from((LOCAL, 0))).unwrap();
    let unavailable = reserved.local_addr().unwrap();
    let route = get(move || async move {
        Json(
            json!({"service_name":"web","group":"lab","client_ip":LOCAL,"request_advice":"direct",
            "instances":[{"node_id":"edge","protocol":"http","host":LOCAL,"port":unavailable.port()}]}),
        )
    });
    let atlas = serve(Router::new().route(proto::PATH_ROUTE, route)).await;
    let mut cfg = CharonConfig::default()
        .with_atlas_url(format!("http://{atlas}"))
        .with_group("lab");
    cfg.webvpn_origin = format!("http://{unavailable}");
    cfg.direct_timeout = Duration::from_millis(200);
    cfg.webvpn_timeout = Duration::from_millis(200);
    let client = CharonClient::new(cfg).unwrap();
    let reg = DynamicDnsRegistry::new("lab.test", LOCAL, Duration::from_secs(60));
    let ferry = serve(build_ferry_router(client, reg)).await;
    let browser = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    for (path, status) in [("/web/health", 502), ("/", 200)] {
        let response = browser
            .get(format!("http://{ferry}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
}
