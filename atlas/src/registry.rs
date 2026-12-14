use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use proto::{CatalogNode, HeartbeatRequest, LocalService, NodeSummary, ServiceInstance};
use tokio::sync::RwLock;



#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub group: String,
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
    pub last_seen: Instant,
}



pub type NodeKey = (String,String);


#[derive(Clone)]
pub struct ServiceRegistry {
    // Key = (group, node_id)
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

    // get the hermess's request
    pub async fn upsert_heartbeat(&self,req:HeartbeatRequest){
        let mut map = self.map.write().await;
        let key: NodeKey = (req.group.clone(),req.node_id.clone());

        let changed = map.get(&key).is_none_or(|prev| {
            prev.campus_ip != req.campus_ip || prev.services != req.services
        });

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
    
    // logout the hermess
    pub async fn deregister(&self,key : &NodeKey) -> bool{
        let removed = self.map.write().await.remove(key).is_some();
        if removed {
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
        removed
    } 

    // others want to get the instances of the service, we give out
    pub async fn healthy_instances(&self, group: &str,service_name:&str) -> Vec<ServiceInstance>{
        let map = self.map.read().await;
        let mut instances: Vec<_> = map.values().filter(|node| node.group == group && node.last_seen.elapsed() <= self.ttl)
            .flat_map(|node| {
            node.services
                .iter()
                .filter(|svc| svc.service_name == service_name && svc.healthy)
                .map(move |svc| ServiceInstance {
                    node_id: node.node_id.clone(),
                    protocol: svc.protocol,
                    host: node.campus_ip.clone(),
                    port: svc.port,
                })
        }).collect();
        drop(map);
        instances.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        instances
    }

    // other want to get all nodes 
    pub async fn list_nodes(&self, group: Option<&str>) -> Vec<NodeSummary> {
        let map = self.map.read().await;

        let mut nodes: Vec<NodeSummary> = map
            .values()
            .filter(|node| {
                node.last_seen.elapsed() <= self.ttl
                    && group.is_none_or(|g| node.group == g)
            })
            .map(|node| NodeSummary {
                group: node.group.clone(),
                node_id: node.node_id.clone(),
                campus_ip: node.campus_ip.clone(),
                services: node.services.clone(),
                last_seen_secs_ago: node.last_seen.elapsed().as_secs(),
            })
            .collect();

        drop(map);
        nodes.sort_by(|a, b| (&a.group, &a.node_id).cmp(&(&b.group, &b.node_id)));
        nodes
    }

    /// 返回指定分组的只读目录快照（供 Charon 同步私有 DNS 与路由表）
    pub async fn catalog(&self, group: &str) -> (u64, Vec<CatalogNode>) {
        let map = self.map.read().await;
        let rev = self.revision();
        let mut nodes: Vec<CatalogNode> = map
            .values()
            .filter(|node| node.group == group && node.last_seen.elapsed() <= self.ttl)
            .map(|node| CatalogNode {
                node_id: node.node_id.clone(),
                campus_ip: node.campus_ip.clone(),
                services: node.services.clone(),
            })
            .collect();
        drop(map);
        nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        (rev, nodes)
    }

    // self clean the dead node
    pub async fn evict_expired(&self) -> usize {
        let mut map = self.map.write().await;
        let num  = map.len();
        map.retain(|_,node|node.last_seen.elapsed() <= self.ttl);
        let evicted = num - map.len();
        if evicted > 0 {
            self.revision.fetch_add(1, Ordering::Relaxed);
        }
        evicted
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Protocol;

    fn sample_heartbeat(group: &str, node_id: &str, ip: &str, healthy: bool) -> HeartbeatRequest {
        HeartbeatRequest {
            group: group.into(),
            node_id: node_id.into(),
            campus_ip: ip.into(),
            services: vec![LocalService {
                service_name: "community-api".into(),
                protocol: Protocol::Http,
                port: 8080,
                healthy,
            }],
            timestamp: 1_797_192_000,
        }
    }

    #[tokio::test]
    async fn upsert_filter_sort_and_deregister() {
        let reg = ServiceRegistry::new(Duration::from_secs(45));
        reg.upsert_heartbeat(sample_heartbeat("test", "orangepi-2", "10.69.1.2", true))
            .await;
        reg.upsert_heartbeat(sample_heartbeat("test", "orangepi-1", "10.69.1.1", true))
            .await;
        reg.upsert_heartbeat(sample_heartbeat("test", "orangepi-3", "10.69.1.3", false))
            .await;
        reg.upsert_heartbeat(sample_heartbeat("prod", "orangepi-1", "10.69.9.1", true))
            .await;

        let instances = reg.healthy_instances("test", "community-api").await;
        let ids: Vec<&str> = instances.iter().map(|i| i.node_id.as_str()).collect();
        assert_eq!(ids, vec!["orangepi-1", "orangepi-2"]);

        assert!(
            reg.deregister(&("test".into(), "orangepi-1".into()))
                .await
        );
        assert!(
            !reg.deregister(&("test".into(), "orangepi-1".into()))
                .await
        );

        let after = reg.healthy_instances("test", "community-api").await;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].node_id, "orangepi-2");

        // prod 组互不影响
        assert_eq!(reg.healthy_instances("prod", "community-api").await.len(), 1);
        assert_eq!(reg.list_nodes(None).await.len(), 3);
        assert_eq!(reg.list_nodes(Some("prod")).await.len(), 1);
    }

    #[tokio::test]
    async fn ttl_expiry_and_eviction() {
        let reg = ServiceRegistry::new(Duration::from_millis(50));
        reg.upsert_heartbeat(sample_heartbeat("test", "orangepi-1", "10.69.1.1", true))
            .await;
        assert_eq!(reg.healthy_instances("test", "community-api").await.len(), 1);

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(reg.healthy_instances("test", "community-api").await.is_empty());
        assert_eq!(reg.evict_expired().await, 1);
        assert_eq!(reg.evict_expired().await, 0);
    }
}
