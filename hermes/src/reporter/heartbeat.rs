use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use proto::{
    DeregisterRequest, DeregisterResponse, HeartbeatRequest, HeartbeatResponse, LocalService,
};
use tracing::{info, warn};

use crate::config::HermesConfig;
use crate::network::detect_campus_ip;
use crate::reporter::health::HealthChecker;

pub struct HeartbeatReporter {
    config: HermesConfig,
    client: reqwest::Client,
    checker: HealthChecker,
}

impl HeartbeatReporter {
    pub fn new(config: HermesConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .context("构建 Atlas HTTP 客户端失败")?;
        let checker = HealthChecker::new(Duration::from_millis(config.health_check_timeout_ms))?;

        Ok(Self {
            config,
            client,
            checker,
        })
    }

    /// 执行一次完整的 IP 探测 + 本地服务探活 + 心跳上报
    pub async fn report_once(&self) -> Result<HeartbeatResponse> {
        let campus_ip = detect_campus_ip(self.config.campus_interface.as_deref())?;

        let mut services = Vec::with_capacity(self.config.services.len());
        for svc in &self.config.services {
            let healthy = self.checker.check(svc).await;
            services.push(LocalService {
                service_name: svc.name.clone(),
                protocol: svc.protocol,
                port: svc.port,
                healthy,
            });
        }

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let req = HeartbeatRequest {
            group: self.config.group.clone(),
            node_id: self.config.node_id.clone(),
            campus_ip: campus_ip.to_string(),
            services,
            timestamp,
        };

        let url = format!("{}{}", self.config.atlas_url, proto::PATH_HEARTBEAT);
        let resp = self
            .client
            .post(&url)
            .header(proto::HEADER_ATLAS_SECRET, &self.config.atlas_secret)
            .json(&req)
            .send()
            .await
            .with_context(|| format!("发送心跳失败: {url}"))?
            .error_for_status()
            .with_context(|| format!("Atlas 拒绝了心跳请求: {url}"))?
            .json::<HeartbeatResponse>()
            .await
            .context("解析心跳响应失败")?;

        let healthy_count = req.services.iter().filter(|s| s.healthy).count();
        info!(
            group = %req.group,
            node_id = %req.node_id,
            campus_ip = %req.campus_ip,
            healthy_services = healthy_count,
            total_services = req.services.len(),
            ttl = resp.ttl,
            "心跳上报成功"
        );

        Ok(resp)
    }

    /// 退出前以 2 秒短超时主动向 Atlas 注销当前节点
    pub async fn deregister(&self) -> Result<()> {
        let url = format!("{}{}", self.config.atlas_url, proto::PATH_DEREGISTER);
        let req = DeregisterRequest {
            group: self.config.group.clone(),
            node_id: self.config.node_id.clone(),
        };

        let resp = self
            .client
            .post(&url)
            .timeout(Duration::from_secs(2))
            .header(proto::HEADER_ATLAS_SECRET, &self.config.atlas_secret)
            .json(&req)
            .send()
            .await
            .with_context(|| format!("发送注销请求失败: {url}"))?
            .error_for_status()
            .with_context(|| format!("Atlas 拒绝了注销请求: {url}"))?
            .json::<DeregisterResponse>()
            .await
            .context("解析注销响应失败")?;

        info!(
            group = %req.group,
            node_id = %req.node_id,
            removed = resp.ok,
            "已向 Atlas 主动注销节点"
        );
        Ok(())
    }

    /// 持续定时上报心跳，收到退出信号时主动注销后退出
    pub async fn run_until_shutdown(&self) {
        let mut ticker = tokio::time::interval(Duration::from_secs(self.config.heartbeat_interval));
        // 若某次上报较慢导致错过节拍，不堆积连发
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    info!("收到退出信号，准备向 Atlas 注销节点...");
                    if let Err(err) = self.deregister().await {
                        warn!(error = %err, "主动注销失败（节点将在 TTL 后自动摘除）");
                    }
                    break;
                }
                _ = ticker.tick() => {
                    if let Err(err) = self.report_once().await {
                        warn!(error = %err, "本次心跳上报失败，将在下一周期重试");
                    }
                }
            }
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
