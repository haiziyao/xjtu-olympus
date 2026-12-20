use std::{
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
};

use tokio::net::UdpSocket;

use crate::DnsResponder;

type Miss = Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 仅监听 IPv4 本机回环的 UDP DNS 服务。由调用方持有监听器或运行任务。
pub struct DnsServer {
    socket: UdpSocket,
    local_addr: SocketAddr,
    responder: DnsResponder,
    on_miss: Option<Miss>,
}

impl DnsServer {
    /// 在 Tokio 网络运行时中绑定 `127.0.0.1:port`，传入 0 由系统分配端口。
    ///
    /// # Errors
    /// 端口冲突或权限不足时返回系统错误，不重试或自动切换到其他端口。
    pub async fn bind(port: u16, responder: DnsResponder) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).await?;
        Self::from_socket(socket, responder)
    }

    /// 接管预留的本机 UDP 端口，避免在系统授权后再次抢占端口。
    ///
    /// # Errors
    /// 仅接受绑定到 IPv4 回环地址的 UDP 套接字。
    pub fn from_socket(socket: UdpSocket, responder: DnsResponder) -> io::Result<Self> {
        let local_addr = socket.local_addr()?;
        if !local_addr.is_ipv4() || !local_addr.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected localhost",
            ));
        }
        Ok(Self {
            socket,
            local_addr,
            responder,
            on_miss: None,
        })
    }

    /// 仅对域内、合法且未登记的服务等待一次异步更新，再用最新快照应答。
    /// 调用方负责网络超时和刷新限频。等待时仍可应答其他已知服务。
    #[must_use]
    pub fn with_miss_handler<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_miss = Some(Box::new(move |name| Box::pin(handler(name))));
        self
    }

    /// 已由当前实例实际占用的监听地址。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 在当前任务内收发 DNS 数据报。停止信号完成或本 Future 被丢弃时释放端口。
    ///
    /// # Errors
    /// 接收失败时返回底层错误，单个客户端的应答投递失败不终止其他查询。
    pub async fn serve_until(self, shutdown: impl Future<Output = ()>) -> io::Result<()> {
        tokio::pin!(shutdown);
        // 一次分配并复用，避免把截断的数据报前缀误当作完整查询。
        let mut buf = vec![0; u16::MAX as usize];
        // Bound pending packet memory even when a local client floods the server.
        let mut pending = tokio::task::JoinSet::<(Vec<u8>, SocketAddr)>::new();
        loop {
            let (reply, peer) = tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                done = pending.join_next(), if !pending.is_empty() => {
                    let Some(Ok((packet,peer))) = done else { continue };
                    (self.responder.respond(&packet),peer)
                }
                received = self.socket.recv_from(&mut buf) => {
                    let (size, peer) = received?;
                    if !peer.ip().is_loopback() || peer.port() == 0 {
                        continue;
                    }
                    let mut missing = None;
                    let reply = self.responder.respond_checked(&buf[..size], &mut missing);
                    if let (Some(handler),Some(host)) = (&self.on_miss, missing)
                        && pending.len() < 64
                    {
                        let packet = buf[..size].to_vec();
                        let update = handler(host);
                        pending.spawn(async move {update.await; (packet,peer)});
                        continue;
                    }
                    (reply,peer)
                }
            };
            if let Some(reply) = reply {
                tokio::select! {
                    biased;
                    _ = &mut shutdown => return Ok(()),
                    _ = self.socket.send_to(&reply, peer) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{WebZone, WebZones};
    use hickory_proto::{
        op::{Message, Query, ResponseCode},
        rr::RecordType,
    };
    use std::{sync::Arc, time::Duration};
    use tokio::sync::Notify;

    #[tokio::test]
    async fn miss_waits_for_new_snapshot_without_blocking_existing_names() {
        let ip = Ipv4Addr::LOCALHOST;
        let zones = Arc::new(std::sync::RwLock::new(Arc::new(
            WebZones::new([WebZone::new("local.test", ip, ["old"]).unwrap()]).unwrap(),
        )));
        let reader = zones.clone();
        let responder = DnsResponder::live(move || reader.read().unwrap().clone(), 0);
        let update = Arc::new(Notify::new());
        let wait = update.clone();
        let server = DnsServer::bind(0, responder)
            .await
            .unwrap()
            .with_miss_handler(move |host| {
                let zones = zones.clone();
                let wait = wait.clone();
                async move {
                    assert_eq!(host, "added.local.test");
                    wait.notified().await;
                    *zones.write().unwrap() = Arc::new(
                        WebZones::new([WebZone::new("local.test", ip, ["old", "added"]).unwrap()])
                            .unwrap(),
                    );
                }
            });
        let client = UdpSocket::bind((ip, 0)).await.unwrap();
        client.connect(server.local_addr()).await.unwrap();
        let task = tokio::spawn(server.serve_until(std::future::pending()));
        for (id, name) in [
            (1, "added.local.test."),
            (2, "old.local.test."),
            (3, "outside.test."),
            (4, "bad.label.local.test."),
        ] {
            let mut query = Message::new();
            query
                .set_id(id)
                .add_query(Query::query(name.parse().unwrap(), RecordType::A));
            client.send(&query.to_vec().unwrap()).await.unwrap();
        }
        for (id, code) in [
            (2, ResponseCode::NoError),
            (3, ResponseCode::Refused),
            (4, ResponseCode::NXDomain),
            (1, ResponseCode::NoError),
        ] {
            if id == 1 {
                update.notify_one();
            }
            let mut packet = [0; 1232];
            let n = tokio::time::timeout(Duration::from_secs(2), client.recv(&mut packet))
                .await
                .unwrap()
                .unwrap();
            let reply = Message::from_vec(&packet[..n]).unwrap();
            assert_eq!(reply.id(), id);
            assert_eq!(reply.response_code(), code);
        }
        task.abort();
    }
}
