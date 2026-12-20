use std::{future::Future, io, sync::Arc, time::Duration};

use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rustls::ServerConfig;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

use crate::proxy::TlsName;

const MAX_CONNECTIONS: usize = 128;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);

fn allowed_entry(addr: std::net::SocketAddr) -> bool {
    let ip = addr.ip();
    ip.is_loopback()
        && !(matches!(addr.port(), 80 | 443)
            && (ip.is_ipv6() || ip == std::net::Ipv4Addr::LOCALHOST))
}

/// 在已绑定的回环地址提供 HTTP/1.1 over TLS，证书由调用方配置。
///
/// 仅将带 SNI 的连接交给路由器。单个连接的握手或 HTTP 错误不会终止监听。
/// 停止信号完成后关闭监听，并取消所有在途连接。需要启用 I/O 和时间的 Tokio 运行时。
///
/// # Errors
/// 拒绝非回环地址、默认回环地址的 80/443 和不支持 HTTP/1.1 的 ALPN 配置。监听失败时返回系统错误。
pub async fn serve_https(
    listener: TcpListener,
    router: Router,
    config: Arc<ServerConfig>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    if !allowed_entry(listener.local_addr()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTTPS 入口要求回环地址，默认回环的 80/443 保留",
        ));
    }
    // 不向浏览器协商当前入口无法处理的协议，也不修改调用方共享的配置。
    let mut config = config;
    if !config.alpn_protocols.is_empty() {
        Arc::make_mut(&mut config)
            .alpn_protocols
            .retain(|p| p == b"http/1.1");
        if config.alpn_protocols.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "HTTPS 入口需要 HTTP/1.1",
            ));
        }
    }
    let acceptor = TlsAcceptor::from(config);
    let mut sessions = JoinSet::new();
    tokio::pin!(shutdown);
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break Ok(()),
            _ = sessions.join_next(), if !sessions.is_empty() => {}
            accepted = listener.accept(), if sessions.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((stream, peer)) if peer.ip().is_loopback() => {
                        sessions.spawn(serve_connection(stream, acceptor.clone(), router.clone()));
                    }
                    Ok(_) => continue,
                    Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted) => continue,
                    Err(e) => break Err(e),
                }
            }
        }
    };
    drop(listener);
    sessions.shutdown().await;
    result
}

async fn serve_connection(stream: TcpStream, acceptor: TlsAcceptor, router: Router) {
    let Ok(Ok(tls)) = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await else {
        return;
    };
    let Some(sni) = tls.get_ref().1.server_name() else {
        return;
    };
    let service = router.layer(Extension(TlsName(sni.to_owned())));
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(tls), TowerToHyperService::new(service))
        .await;
}

#[cfg(test)]
mod tests {
    use super::allowed_entry;

    #[test]
    fn reserve_default_web_ports() {
        for addr in [
            "127.0.0.1:80",
            "127.0.0.1:443",
            "[::1]:443",
            "0.0.0.0:443",
            "192.168.1.2:8443",
        ] {
            assert!(!allowed_entry(addr.parse().unwrap()), "{addr}");
        }
        for addr in ["127.77.88.1:443", "127.0.0.1:54433"] {
            assert!(allowed_entry(addr.parse().unwrap()), "{addr}");
        }
    }
}
