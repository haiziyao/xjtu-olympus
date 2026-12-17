use std::net::Ipv4Addr;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::TcpStream;

use crate::config::ServiceConfig;

pub struct HealthChecker {
    client: reqwest::Client,
    timeout: Duration,
}

impl HealthChecker {
    pub fn new(timeout: Duration) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .context("构建本地探活 HTTP 客户端失败")?;
        Ok(Self { client, timeout })
    }

    /// 探活单个本机服务：配置了 health_check 走 HTTP GET 2xx，否则测 TCP 127.0.0.1:{port}
    pub async fn check(&self, service: &ServiceConfig) -> bool {
        if let Some(url) = &service.health_check {
            return self
                .client
                .get(url.clone())
                .send()
                .await
                .is_ok_and(|resp| resp.status().is_success());
        }

        let addr = (Ipv4Addr::LOCALHOST, service.port.into_inner());
        matches!(
            tokio::time::timeout(self.timeout, TcpStream::connect(addr)).await,
            Ok(Ok(_))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Protocol;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tcp_health_check_detects_open_and_closed_ports() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let open_port = listener.local_addr().unwrap().port();

        let checker = HealthChecker::new(Duration::from_millis(300)).unwrap();
        let open_svc = ServiceConfig {
            name: "test-svc".parse().unwrap(),
            protocol: Protocol::Http,
            port: open_port.try_into().unwrap(),
            health_check: None,
        };
        assert!(checker.check(&open_svc).await);

        drop(listener);
        assert!(!checker.check(&open_svc).await);
    }
}
