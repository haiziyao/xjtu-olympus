use std::{
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr},
};

use tokio::net::UdpSocket;

use crate::DnsResponder;

/// 仅监听 IPv4 本机回环的 UDP DNS 服务。由调用方持有监听器或运行任务。
pub struct DnsServer {
    socket: UdpSocket,
    local_addr: SocketAddr,
    responder: DnsResponder,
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
        })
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
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                received = self.socket.recv_from(&mut buf) => {
                    let (size, peer) = received?;
                    if !peer.ip().is_loopback() || peer.port() == 0 {
                        continue;
                    }
                    if let Some(reply) = self.responder.respond(&buf[..size]) {
                        tokio::select! {
                            biased;
                            _ = &mut shutdown => return Ok(()),
                            _ = self.socket.send_to(&reply, peer) => {}
                        }
                    }
                }
            }
        }
    }
}
