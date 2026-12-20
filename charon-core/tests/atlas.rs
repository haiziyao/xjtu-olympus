#![cfg(feature = "atlas")]
use charon_core::atlas::AtlasClient;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn reply(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn mock(replies: Vec<String>) -> (AtlasClient, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/prefix/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for response in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(socket.read_u8().await.unwrap());
            }
            requests.push(String::from_utf8(buf).unwrap());
            socket.write_all(response.as_bytes()).await.unwrap();
        }
        requests
    });
    (AtlasClient::new(&url, "Test").unwrap(), task)
}

#[tokio::test]
async fn filters_group_health_protocol_and_revalidates() {
    let body = r#"{"ttl":33,"request_advice":"direct","nodes":[
      {"group":"other","campus_ip":"192.0.2.7","services":[{"service_name":"other","protocol":"http","port":8080,"healthy":true}]},
      {"campus_ip":"192.0.2.10","services":[
        {"service_name":"web","protocol":"http","port":8080,"healthy":true},
        {"service_name":"web","protocol":"http","port":8080,"healthy":true},
        {"service_name":"web","protocol":"https","port":8443,"healthy":true},
        {"service_name":"dead","protocol":"http","port":8081,"healthy":false},
        {"service_name":"db","protocol":"tcp","port":1234,"healthy":true}]}]}"#;
    let (client, log) = mock(vec![
        reply("200 OK", "ETag: \"rev1\"\r\n", body),
        reply("304 Not Modified", "", ""),
    ])
    .await;
    let snap = client.fetch(None).await.unwrap().unwrap();
    assert_eq!(snap.ttl, 33);
    assert!(snap.direct);
    assert_eq!(snap.services.len(), 1);
    let web = &snap.services["web"];
    assert_eq!(web.len(), 2);
    assert_eq!(web[0].addr.to_string(), "192.0.2.10:8080");
    assert!(!web[0].https);
    assert!(web[1].https);
    assert_eq!(snap.etag.as_deref(), Some("\"rev1\""));
    assert!(client.fetch(snap.etag.as_deref()).await.unwrap().is_none());
    let requests = log.await.unwrap();
    assert!(requests[0].starts_with("GET /prefix/api/v1/nodes?group=test "));
    for request in &requests {
        let mut values = request
            .lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(name, _)| name.eq_ignore_ascii_case(proto::HEADER_ATLAS_SECRET));
        assert_eq!(values.next().map(|(_, v)| v), Some("X-XJTU-Atlas-Secret"));
        assert!(values.next().is_none());
    }
    assert!(requests[1].contains("if-none-match: \"rev1\""));
}

#[tokio::test]
async fn rejects_redirect_unsolicited_304_and_damaged_snapshots() {
    let (client, log) = mock(vec![
        reply("302 Found", "Location: /leak\r\n", ""),
        reply("304 Not Modified", "", ""),
        reply("200 OK", "", "sample-secret"),
        "HTTP/1.1 200 OK\r\nContent-Length: 3000000\r\n\r\n".to_owned(),
        reply("200 OK", "", r#"{"nodes":[]}"#),
    ])
    .await;
    for _ in 0..4 {
        let err = client.fetch(None).await.unwrap_err();
        assert!(!format!("{err:?}").contains("sample-secret"));
    }
    let empty = client.fetch(None).await.unwrap().unwrap();
    assert!(!empty.direct && empty.services.is_empty());
    assert!(log.await.unwrap().iter().all(|req| !req.contains("/leak")));
}

#[test]
fn rejects_unsafe_configuration() {
    for url in [
        "http://example.com",
        "https://user@example.com",
        "https://example.com?secret=test",
    ] {
        assert!(AtlasClient::new(url, "test").is_err());
    }
    assert!(AtlasClient::new("https://example.com", "bad\ngroup").is_err());
}
