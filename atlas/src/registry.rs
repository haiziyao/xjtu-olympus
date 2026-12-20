use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use proto::{
    GroupName, HeartbeatRequest, LocalService, NodeId, NodeSummary, ServiceInstance, ServiceName,
};
use tokio::sync::RwLock;
use tracing::info;

#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub group: GroupName,
    pub node_id: NodeId,
    pub campus_ip: IpAddr,
    pub services: Vec<LocalService>,
    pub last_seen: Instant,
}

pub type NodeKey = (GroupName, NodeId);

#[derive(Clone)]
pub struct ServiceRegistry {
    /// Key = (group, node_id)
    map: Arc<RwLock<HashMap<NodeKey, NodeRecord>>>,
    revision: Arc<AtomicU64>,
    ttl: Duration,
}

impl ServiceRegistry {
    pub fn new(ttl: Duration) -> Self {
        Self {
            map: Arc::new(RwLock::new(HashMap::new())),
            revision: Arc::new(AtomicU64::new(1)),
            ttl,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// 接收并更新 hermes 节点心跳
    pub async fn upsert_heartbeat(&self, req: HeartbeatRequest) {
        let mut map = self.map.write().await;
        let key: NodeKey = (req.group.clone(), req.node_id.clone());

        let changed = map
            .get(&key)
            .is_none_or(|prev| prev.campus_ip != req.campus_ip || prev.services != req.services);

        let record = NodeRecord {
            group: req.group,
            node_id: req.node_id,
            campus_ip: req.campus_ip,
            services: req.services,
            last_seen: Instant::now(),
        };

        map.insert(key, record);
        if changed {
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 主动注销 hermes 节点
    pub async fn deregister(&self, key: &NodeKey) -> bool {
        let removed = self.map.write().await.remove(key).is_some();
        if removed {
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
        removed
    }

    /// 查询指定分组与服务名的所有健康实例
    pub async fn healthy_instances(
        &self,
        group: &GroupName,
        service_name: &ServiceName,
    ) -> Vec<ServiceInstance> {
        let map = self.map.read().await;
        let mut instances: Vec<_> = map
            .values()
            .filter(|node| node.group == *group && node.last_seen.elapsed() <= self.ttl)
            .flat_map(|node| {
                node.services
                    .iter()
                    .filter(|svc| svc.service_name == *service_name && svc.healthy)
                    .map(move |svc| ServiceInstance {
                        node_id: node.node_id.clone(),
                        protocol: svc.protocol,
                        host: node.campus_ip,
                        port: svc.port,
                    })
            })
            .collect();
        drop(map);
        instances.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        instances
    }

    /// 列出所有未过期节点（可按分组过滤）
    pub async fn list_nodes(&self, group: Option<&GroupName>) -> Vec<NodeSummary> {
        let map = self.map.read().await;

        let mut nodes: Vec<NodeSummary> = map
            .values()
            .filter(|node| {
                node.last_seen.elapsed() <= self.ttl && group.is_none_or(|g| node.group == *g)
            })
            .map(|node| NodeSummary {
                group: node.group.clone(),
                node_id: node.node_id.clone(),
                campus_ip: node.campus_ip,
                services: node.services.clone(),
                last_seen_secs_ago: node.last_seen.elapsed().as_secs(),
            })
            .collect();

        drop(map);
        nodes.sort_by(|a, b| (&a.group, &a.node_id).cmp(&(&b.group, &b.node_id)));
        nodes
    }

    /// 返回在线节点列表及当前全局变更版本号（供 `GET /api/v1/nodes` 做 ETag/304 协商缓存）
    pub async fn list_nodes_with_revision(
        &self,
        group: Option<&GroupName>,
    ) -> (u64, Vec<NodeSummary>) {
        let rev = self.revision();
        let nodes = self.list_nodes(group).await;
        (rev, nodes)
    }

    /// 启动定期清理任务，首次 tick 立即触发。
    pub fn spawn_eviction_task(&self, interval_secs: u64) {
        let registry = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            loop {
                ticker.tick().await;
                let evicted = registry.evict_expired().await;
                if evicted > 0 {
                    info!(target: env!("CARGO_CRATE_NAME"), evicted, "已清理过期节点");
                }
            }
        });
    }

    /// 清理超过 TTL 未续租的节点
    async fn evict_expired(&self) -> usize {
        let mut map = self.map.write().await;
        let before = map.len();
        map.retain(|_, node| node.last_seen.elapsed() <= self.ttl);
        let evicted = before - map.len();
        if evicted > 0 {
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
        evicted
    }
}
