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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::CharonConfig, dns::DnsLookup};
    use axum::{
        Json, Router,
        extract::Query,
        http::{HeaderMap, StatusCode, header},
        response::IntoResponse,
        routing::get,
    };
    use serde_json::json;
    use std::net::Ipv4Addr;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn atlas_snapshot_drives_dns_and_revalidates_with_etag() {
        const TAG: &str = "\"rev-7\"";
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let atlas = Router::new().route(
            proto::PATH_NODES,
            get(move |Query(query): Query<proto::NodesQuery>, headers: HeaderMap| {
                let tx = tx.clone();
                async move {
                    assert_eq!(query.group.unwrap().as_str(), "lab");
                    assert_eq!(headers[proto::HEADER_ATLAS_SECRET], "fixture");
                    let tag = headers.get(header::IF_NONE_MATCH);
                    tx.send(tag.is_some()).unwrap();
                    if let Some(tag) = tag {
                        assert_eq!(tag, TAG);
                        return StatusCode::NOT_MODIFIED.into_response();
                    }
                    let snapshot = json!({
                        "revision": 7, "request_advice": "direct", "ttl": 45,
                        "nodes": [{
                            "group": "lab", "node_id": "node-1", "campus_ip": "192.0.2.5",
                            "last_seen_secs_ago": 0,
                            "services": [
                                {"service_name":"portal","protocol":"http","port":8080,"healthy":true},
                                {"service_name":"offline","protocol":"http","port":8081,"healthy":false}
                            ]
                        }]
                    });
                    ([(header::ETAG, TAG)], Json(snapshot)).into_response()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = CharonConfig::default()
            .with_atlas_url(format!("http://{}", listener.local_addr().unwrap()))
            .with_group("lab")
            .with_atlas_secret("fixture");
        let server = tokio::spawn(async move { axum::serve(listener, atlas).await.unwrap() });
        let registry =
            DynamicDnsRegistry::new("lab.test", Ipv4Addr::LOCALHOST, Duration::from_secs(60));
        let syncer = AtlasSyncer::new(
            CharonClient::new(cfg).unwrap(),
            registry.clone(),
            Duration::from_secs(10),
        );
        for (force, conditional) in [(false, false), (false, true), (true, false)] {
            assert!(syncer.sync_once(force).await);
            assert_eq!(rx.try_recv().unwrap(), conditional);
            assert_eq!(registry.snapshot().await.unwrap().revision, 7);
            assert!(matches!(
                registry.lookup_dns("portal.lab.test", false).await,
                DnsLookup::Resolved { ips, srvs, .. }
                    if ips == [Ipv4Addr::new(192,0,2,5)] && srvs == [(8080, "node-1.lab.test".into())]
            ));
            assert_eq!(
                registry.lookup_dns("offline.lab.test", false).await,
                DnsLookup::NotFound
            );
        }
        server.abort();
    }
}
