use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, ensure};
use proto::{DeregisterRequest, DeregisterResponse, HeartbeatRequest, HeartbeatResponse};
use reqwest::{
    StatusCode,
    header::{HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::{Serialize, de::DeserializeOwned};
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
        let mut secret = HeaderValue::from_str(config.atlas_secret.expose())
            .context("构建 Atlas 鉴权请求头失败")?;
        secret.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(proto::HEADER_ATLAS_SECRET, secret);
        let client = reqwest::Client::builder()
            .default_headers(headers)
            // 自定义鉴权头不能随重定向发送到其他地址。
            .redirect(Policy::none())
            .build()
            .context("构建 Atlas HTTP 客户端失败")?;
        let checker = HealthChecker::new(Duration::from_millis(config.health_check_timeout_ms))?;

        Ok(Self {
            config,
            client,
            checker,
        })
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
        timeout: Duration,
    ) -> Result<T> {
        let mut url = self.config.atlas_url.clone();
        url.set_path(&format!("{}{path}", url.path().trim_end_matches('/')));
        let resp = self
            .client
            .post(url)
            .timeout(timeout)
            .json(body)
            .send()
            .await
            .map_err(atlas_request_error)?;
        let status = resp.status();
        ensure!(
            status != StatusCode::UNAUTHORIZED,
            "Atlas 鉴权失败 (HTTP 401)，请检查 atlas_secret"
        );
        ensure!(status.is_success(), "Atlas 请求失败 (HTTP {status})");
        resp.json().await.map_err(atlas_request_error)
    }

    /// 执行一次完整的 IP 探测 + 本地服务探活 + 心跳上报
    async fn report_once(&self) -> Result<()> {
        let campus_ip = detect_campus_ip(self.config.campus_interface.as_deref())?;

        let mut services = Vec::with_capacity(self.config.services.len());
        for svc in &self.config.services {
            let healthy = self.checker.check(svc).await;
            services.push(svc.local_service(healthy));
        }

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let req = HeartbeatRequest {
            group: self.config.group.clone(),
            node_id: self.config.node_id.clone(),
            campus_ip,
            services,
            timestamp,
        };

        let resp: HeartbeatResponse = self
            .post(proto::PATH_HEARTBEAT, &req, Duration::from_secs(5))
            .await?;
        ensure!(resp.ok, "Atlas 未确认心跳");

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

        Ok(())
    }

    /// 退出前以 2 秒短超时主动向 Atlas 注销当前节点
    async fn deregister(&self) -> Result<()> {
        let req = DeregisterRequest {
            group: self.config.group.clone(),
            node_id: self.config.node_id.clone(),
        };

        let resp: DeregisterResponse = self
            .post(proto::PATH_DEREGISTER, &req, Duration::from_secs(2))
            .await?;

        info!(
            group = %req.group,
            node_id = %req.node_id,
            removed = resp.ok,
            "Atlas 已处理注销请求"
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
                biased;
                _ = &mut shutdown => break,
                // 同时监听退出信号，避免慢探活或心跳占用注销时间。
                result = async {
                    ticker.tick().await;
                    self.report_once().await
                } => {
                    if let Err(err) = result {
                        warn!(error = %err, "本次心跳上报失败，将在下一周期重试");
                        // 失败后等满一个周期，避免慢响应后立即补发。
                        ticker.reset();
                    }
                }
            }
        }

        info!("收到退出信号，准备向 Atlas 注销节点...");
        if let Err(err) = self.deregister().await {
            warn!(error = %err, "主动注销失败（节点将在 TTL 后自动摘除）");
        }
    }
}

// reqwest 错误链可能含有完整 URL 或响应正文。
fn atlas_request_error(err: reqwest::Error) -> anyhow::Error {
    if err.is_timeout() {
        anyhow!("Atlas 请求超时")
    } else if err.is_connect() {
        anyhow!("无法连接 Atlas")
    } else if err.is_decode() {
        anyhow!("解析 Atlas 响应失败")
    } else {
        anyhow!("Atlas 请求失败")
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
