#![cfg(feature = "dns-server")]

use charon_core::{DnsResponder, DnsServer, WebZone, WebZones};
use hickory_proto::{
    op::{Message, MessageType, Query, ResponseCode},
    rr::{RData, RecordType, rdata::A},
};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{net::UdpSocket, sync::oneshot, time::timeout};

#[tokio::test]
async fn udp_server_handles_private_queries_after_a_malformed_packet() {
    let ip = Ipv4Addr::LOCALHOST;
    let zone = WebZone::new("lab.test", ip, ["web"]).unwrap();
    let responder = DnsResponder::new(WebZones::new([zone]).unwrap(), 15);
    let server = DnsServer::bind(0, responder).await.unwrap();
    let addr = server.local_addr();
    assert_eq!(addr.ip(), ip);
    assert_ne!(addr.port(), 0);

    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve_until(async move {
        let _ = rx.await;
    }));
    let client = UdpSocket::bind((ip, 0)).await.unwrap();
    client.connect(addr).await.unwrap();

    // 截断的 DNS 头应被丢弃，下一次收到的响应必须对应合法查询。
    client.send(&[0x12, 0x34]).await.unwrap();
    let mut buf = [0; 1232];
    for (id, host, expected) in [
        (1, "web.lab.test.", ResponseCode::NoError),
        (2, "missing.lab.test.", ResponseCode::NXDomain),
        (3, "web.other.test.", ResponseCode::Refused),
    ] {
        let mut query = Message::new();
        query
            .set_id(id)
            .add_query(Query::query(host.parse().unwrap(), RecordType::A));
        client.send(&query.to_vec().unwrap()).await.unwrap();
        let len = timeout(Duration::from_secs(2), client.recv(&mut buf))
            .await
            .expect("DNS response timed out")
            .unwrap();
        let reply = Message::from_vec(&buf[..len]).unwrap();
        assert_eq!(reply.message_type(), MessageType::Response);
        assert_eq!(reply.id(), id);
        assert_eq!(reply.queries(), query.queries());
        assert_eq!(reply.response_code(), expected);
        if expected == ResponseCode::NoError {
            assert_eq!(reply.answers().len(), 1);
            assert_eq!(reply.answers()[0].data(), &RData::A(A(ip)));
        } else {
            assert!(reply.answers().is_empty());
        }
    }

    tx.send(()).unwrap();
    timeout(Duration::from_secs(2), task)
        .await
        .expect("DNS shutdown timed out")
        .unwrap()
        .unwrap();
}
