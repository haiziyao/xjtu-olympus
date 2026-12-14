use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::client::CharonClient;
use crate::dns::registry::DynamicDnsRegistry;

/// 周期向 Atlas `/api/v1/nodes` 同步分组节点与服务快照（支持 ETag/304 省流）
#[derive(Clone)]
pub struct AtlasSyncer {
    client: CharonClient,
    registry: DynamicDnsRegistry,
    interval: Duration,
    last_etag: Arc<Mutex<Option<String>>>,
}

impl AtlasSyncer {
    pub fn new(client: CharonClient, registry: DynamicDnsRegistry, interval: Duration) -> Self {
        Self {
            client,
            registry,
            interval,
            last_etag: Arc::new(Mutex::new(None)),
        }
    }

    /// 立即同步一次（force=true 时忽略 ETag 强制拉取）
    pub async fn sync_once(&self, force: bool) -> bool {
        let etag = if force {
            None
        } else {
            self.last_etag.lock().await.clone()
        };

        match self.client.fetch_nodes(etag.as_deref()).await {
            Ok(Some((nodes_resp, new_etag))) => {
                let node_count = nodes_resp.nodes.len();
                let advice = nodes_resp.request_advice;
                let rev = nodes_resp.revision;
                let group = &self.client.config().group;
                self.registry.update_from_nodes(group, nodes_resp).await;
                *self.last_etag.lock().await = new_etag;
                info!(
                    group = %group,
                    revision = rev,
                    nodes = node_count,
                    advice = ?advice,
                    "已同步 Atlas 私有 DNS 节点快照"
                );
                true
            }
            Ok(None) => {
                self.registry.touch_freshness().await;
                debug!("Atlas 节点列表无变更 (304 Not Modified)，已续期本地快照");
                true
            }
            Err(err) => {
                warn!(error = %err, "同步 Atlas 节点列表失败，继续沿用宽限期内的本地快照");
                false
            }
        }
    }

    /// 持续后台同步循环，直到收到 shutdown 信号
    pub async fn run_until_shutdown(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    self.sync_once(false).await;
                }
            }
        }
    }
}
