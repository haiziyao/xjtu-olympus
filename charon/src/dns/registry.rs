use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::{NodeSummary, NodesResponse, Protocol, RequestAdvice, ServiceInstance};
use tokio::sync::RwLock;

/// DNS 查询匹配结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsLookup {
    /// 不属于 Charon 接管的私有命名空间（应返回 REFUSED）
    OutsideZone,
    /// 属于私有命名空间，但当前无活跃记录（应返回 NXDOMAIN）
    NotFound,
    /// 命中有效记录
    Resolved {
        ips: Vec<Ipv4Addr>,
        txt: String,
        /// (port, target_fqdn) 供 SRV 查询使用
        srvs: Vec<(u16, String)>,
    },
}

/// Layer 2 按 HTTP Host 头解析出的路由目标
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostTarget {
    /// 根域（如 hub.xjtu.cn）-> 展示本地状态与快捷导航页
    Apex,
    /// 服务级域名（如 community-api.hub.xjtu.cn）
    Service { service_name: String },
    /// 节点级域名（如 orangepi-1.hub.xjtu.cn）-> 指向该节点上的具体 HTTP/HTTPS 实例
    Node {
        node_id: String,
        instance: ServiceInstance,
    },
}

#[derive(Debug, Clone)]
pub struct CatalogSnapshot {
    pub group: String,
    pub revision: u64,
    pub client_ip: String,
    pub request_advice: RequestAdvice,
    pub nodes: Vec<NodeSummary>,
    pub updated_at: Instant,
}

#[derive(Debug, Clone)]
struct RegistryState {
    ferry_ip: Ipv4Addr,
    route_nonstandard_http_via_ferry: bool,
    snapshot: Option<CatalogSnapshot>,
    /// label -> NodeSummary
    nodes_by_label: HashMap<String, NodeSummary>,
    /// label -> (service_name, healthy instances)
    services_by_label: HashMap<String, (String, Vec<ServiceInstance>)>,
}

/// 动态私有 DNS 与 Host 路由注册表（由 Atlas Catalog 同步驱动）
#[derive(Clone)]
pub struct DynamicDnsRegistry {
    zone: String,
    stale_grace: Duration,
    inner: Arc<RwLock<RegistryState>>,
}

impl DynamicDnsRegistry {
    pub fn new(zone: impl Into<String>, ferry_ip: Ipv4Addr, stale_grace: Duration) -> Self {
        let zone = normalize_fqdn(&zone.into());
        Self {
            zone,
            stale_grace,
            inner: Arc::new(RwLock::new(RegistryState {
                ferry_ip,
                route_nonstandard_http_via_ferry: false,
                snapshot: None,
                nodes_by_label: HashMap::new(),
                services_by_label: HashMap::new(),
            })),
        }
    }

    pub fn zone(&self) -> &str {
        &self.zone
    }

    /// 切换本地摆渡回环地址与是否对非 80 端口 HTTP 服务启用本地免端口转发
    pub async fn set_ferry_mode(&self, ferry_ip: Ipv4Addr, route_nonstandard_http_via_ferry: bool) {
        let mut guard = self.inner.write().await;
        guard.ferry_ip = ferry_ip;
        guard.route_nonstandard_http_via_ferry = route_nonstandard_http_via_ferry;
    }

    /// 原子更新来自 Atlas `/api/v1/nodes` 的最新节点与服务快照
    pub async fn update_from_nodes(&self, group: &str, resp: NodesResponse) {
        let mut nodes_by_label = HashMap::new();
        let mut services_by_label: HashMap<String, (String, Vec<ServiceInstance>)> = HashMap::new();

        for node in &resp.nodes {
            let node_label = sanitize_label(&node.node_id);
            if !node_label.is_empty() {
                nodes_by_label.insert(node_label, node.clone());
            }

            for svc in &node.services {
                if !svc.healthy {
                    continue;
                }
                let svc_label = sanitize_label(&svc.service_name);
                if svc_label.is_empty() {
                    continue;
                }
                let entry = services_by_label
                    .entry(svc_label)
                    .or_insert_with(|| (svc.service_name.clone(), Vec::new()));
                entry.1.push(ServiceInstance {
                    node_id: node.node_id.clone(),
                    protocol: svc.protocol,
                    host: node.campus_ip.clone(),
                    port: svc.port,
                });
            }
        }

        for (_, instances) in services_by_label.values_mut() {
            instances.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        }

        let snapshot = CatalogSnapshot {
            group: group.to_string(),
            revision: resp.revision,
            client_ip: resp.client_ip,
            request_advice: resp.request_advice,
            nodes: resp.nodes,
            updated_at: Instant::now(),
        };

        let mut guard = self.inner.write().await;
        guard.snapshot = Some(snapshot);
        guard.nodes_by_label = nodes_by_label;
        guard.services_by_label = services_by_label;
    }

    /// 收到 Atlas 304 Not Modified 时续期本地快照的活跃时间戳，防止宽限期误判过期
    pub async fn touch_freshness(&self) {
        let mut guard = self.inner.write().await;
        if let Some(snap) = guard.snapshot.as_mut() {
            snap.updated_at = Instant::now();
        }
    }

    /// 读取当前有效快照（超过宽限期返回 None）
    pub async fn snapshot(&self) -> Option<CatalogSnapshot> {
        let guard = self.inner.read().await;
        guard
            .snapshot
            .as_ref()
            .filter(|s| s.updated_at.elapsed() <= self.stale_grace)
            .cloned()
    }

    /// Layer 1：解析私有 DNS 域名
    pub async fn lookup_dns(&self, raw_name: &str, direct_cooled_down: bool) -> DnsLookup {
        let name = normalize_fqdn(raw_name);
        if name == self.zone {
            let guard = self.inner.read().await;
            return DnsLookup::Resolved {
                ips: vec![guard.ferry_ip],
                txt: format!("olympus-zone={};mode=portal", self.zone),
                srvs: vec![],
            };
        }

        let Some(sub) = strip_zone_suffix(&name, &self.zone) else {
            return DnsLookup::OutsideZone;
        };

        let guard = self.inner.read().await;
        let Some(snap) = guard
            .snapshot
            .as_ref()
            .filter(|s| s.updated_at.elapsed() <= self.stale_grace)
        else {
            return DnsLookup::NotFound;
        };

        let use_direct = snap.request_advice == RequestAdvice::Direct && !direct_cooled_down;

        // 支持显式消歧后缀：<node>.node.<zone> 与 <svc>.svc.<zone>
        if let Some(node_label) = sub.strip_suffix(".node") {
            return self.resolve_node_dns(&guard, node_label, use_direct);
        }
        if let Some(svc_label) = sub.strip_suffix(".svc") {
            return self.resolve_service_dns(&guard, svc_label, use_direct);
        }

        // 支持 _<service>._tcp.<zone> 的 SRV 标准查询
        if let Some(rest) = sub.strip_prefix('_')
            && let Some(svc_label) = rest.strip_suffix("._tcp")
        {
            return self.resolve_service_dns(&guard, svc_label, use_direct);
        }

        // 短域名：Service 优先，未命中则查 Node
        if guard.services_by_label.contains_key(sub) {
            return self.resolve_service_dns(&guard, sub, use_direct);
        }
        if guard.nodes_by_label.contains_key(sub) {
            return self.resolve_node_dns(&guard, sub, use_direct);
        }

        DnsLookup::NotFound
    }

    fn resolve_node_dns(
        &self,
        state: &RegistryState,
        node_label: &str,
        use_direct: bool,
    ) -> DnsLookup {
        let Some(node) = state.nodes_by_label.get(node_label) else {
            return DnsLookup::NotFound;
        };
        let Ok(campus_ip) = node.campus_ip.parse::<Ipv4Addr>() else {
            return DnsLookup::NotFound;
        };
        let ip = if use_direct {
            campus_ip
        } else {
            state.ferry_ip
        };
        let mode = if use_direct { "direct" } else { "ferry" };
        let srvs = node
            .services
            .iter()
            .filter(|s| s.healthy)
            .map(|s| (s.port, format!("{node_label}.{}", self.zone)))
            .collect();

        DnsLookup::Resolved {
            ips: vec![ip],
            txt: format!("kind=node;node={};campus_ip={};mode={mode}", node.node_id, campus_ip),
            srvs,
        }
    }

    fn resolve_service_dns(
        &self,
        state: &RegistryState,
        svc_label: &str,
        use_direct: bool,
    ) -> DnsLookup {
        let Some((svc_name, instances)) = state.services_by_label.get(svc_label) else {
            return DnsLookup::NotFound;
        };
        if instances.is_empty() {
            return DnsLookup::NotFound;
        }

        // 若启用了免端口 80 转发桥且服务是跑在非 80 端口上的 HTTP 站点（如 welcome:18081），
        // 即使在校内也先过本地 Layer 2 透明转发再直连 10.x.x.x:18081，保证浏览器 http://<svc>.hub.xjtu.cn 免端口可用
        let needs_port_rewrite = state.route_nonstandard_http_via_ferry
            && instances
                .iter()
                .all(|inst| inst.protocol == Protocol::Http && inst.port != 80);

        let ips: Vec<Ipv4Addr> = if use_direct && !needs_port_rewrite {
            let mut list = Vec::new();
            for inst in instances {
                if let Ok(ip) = inst.host.parse::<Ipv4Addr>()
                    && !list.contains(&ip)
                {
                    list.push(ip);
                }
            }
            list
        } else {
            vec![state.ferry_ip]
        };

        if ips.is_empty() {
            return DnsLookup::NotFound;
        }

        let mode = if use_direct && !needs_port_rewrite {
            "direct"
        } else {
            "ferry"
        };
        let srvs = instances
            .iter()
            .map(|inst| (inst.port, format!("{}.{}", sanitize_label(&inst.node_id), self.zone)))
            .collect();

        DnsLookup::Resolved {
            ips,
            txt: format!(
                "kind=service;service={svc_name};instances={};mode={mode}",
                instances.len()
            ),
            srvs,
        }
    }

    /// Layer 2：根据 HTTP 请求的 Host 头反查路由目标（供 Host 透明摆渡代理使用）
    pub async fn resolve_host(
        &self,
        raw_host: &str,
        requested_port: Option<u16>,
    ) -> Option<HostTarget> {
        let host = normalize_fqdn(raw_host);
        if host == self.zone {
            return Some(HostTarget::Apex);
        }
        let sub = strip_zone_suffix(&host, &self.zone)?;

        let guard = self.inner.read().await;
        let _snap = guard
            .snapshot
            .as_ref()
            .filter(|s| s.updated_at.elapsed() <= self.stale_grace)?;

        if let Some(node_label) = sub.strip_suffix(".node") {
            return Self::pick_node_http_target(&guard, node_label, requested_port);
        }
        if let Some(svc_label) = sub.strip_suffix(".svc") {
            return guard
                .services_by_label
                .get(svc_label)
                .map(|(name, _)| HostTarget::Service {
                    service_name: name.clone(),
                });
        }

        if let Some((svc_name, _)) = guard.services_by_label.get(sub) {
            return Some(HostTarget::Service {
                service_name: svc_name.clone(),
            });
        }

        Self::pick_node_http_target(&guard, sub, requested_port)
    }

    fn pick_node_http_target(
        state: &RegistryState,
        node_label: &str,
        requested_port: Option<u16>,
    ) -> Option<HostTarget> {
        let node = state.nodes_by_label.get(node_label)?;
        let http_svcs: Vec<_> = node
            .services
            .iter()
            .filter(|s| s.healthy && matches!(s.protocol, Protocol::Http | Protocol::Https))
            .collect();

        // 若请求带了非 80 端口且恰好命中节点上的某项 HTTP/HTTPS 服务，优先匹配该端口；
        // 否则优先选 welcome 门户页，再选 community-api，再选首个 HTTP/HTTPS 服务
        let chosen = requested_port
            .filter(|&p| p != 80)
            .and_then(|p| http_svcs.iter().find(|s| s.port == p).copied())
            .or_else(|| {
                http_svcs
                    .iter()
                    .find(|s| s.service_name == "welcome")
                    .copied()
            })
            .or_else(|| {
                http_svcs
                    .iter()
                    .find(|s| s.service_name == "community-api")
                    .copied()
            })
            .or_else(|| {
                http_svcs
                    .iter()
                    .find(|s| s.protocol == Protocol::Http)
                    .copied()
            })
            .or_else(|| http_svcs.first().copied())?;

        Some(HostTarget::Node {
            node_id: node.node_id.clone(),
            instance: ServiceInstance {
                node_id: node.node_id.clone(),
                protocol: chosen.protocol,
                host: node.campus_ip.clone(),
                port: chosen.port,
            },
        })
    }
}

pub fn normalize_fqdn(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(63));
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c);
        } else {
            out.push('-');
        }
        if out.len() >= 63 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn strip_zone_suffix<'a>(fqdn: &'a str, zone: &str) -> Option<&'a str> {
    let stripped = fqdn.strip_suffix(zone)?;
    stripped.strip_suffix('.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::LocalService;

    fn sample_nodes(advice: RequestAdvice) -> NodesResponse {
        NodesResponse {
            revision: 2,
            client_ip: "114.219.141.2".into(),
            request_advice: advice,
            ttl: 45,
            nodes: vec![NodeSummary {
                group: "prod".into(),
                node_id: "orangepi-1".into(),
                campus_ip: "10.69.254.9".into(),
                services: vec![
                    LocalService {
                        service_name: "community-api".into(),
                        protocol: Protocol::Http,
                        port: 8080,
                        healthy: true,
                    },
                    LocalService {
                        service_name: "mysql".into(),
                        protocol: Protocol::Tcp,
                        port: 3306,
                        healthy: true,
                    },
                ],
                last_seen_secs_ago: 2,
            }],
        }
    }

    #[tokio::test]
    async fn resolves_node_and_service_in_campus_and_off_campus() {
        let reg = DynamicDnsRegistry::new(
            "hub.xjtu.cn",
            Ipv4Addr::LOCALHOST,
            Duration::from_secs(180),
        );

        // 校内模式：返回真实校园网 IP 10.69.254.9
        reg.update_from_nodes("prod", sample_nodes(RequestAdvice::Direct))
            .await;
        assert!(matches!(
            reg.lookup_dns("orangepi-1.hub.xjtu.cn.", false).await,
            DnsLookup::Resolved { ref ips, .. } if ips == &vec![Ipv4Addr::new(10, 69, 254, 9)]
        ));
        assert!(matches!(
            reg.lookup_dns("community-api.hub.xjtu.cn", false).await,
            DnsLookup::Resolved { ref ips, .. } if ips == &vec![Ipv4Addr::new(10, 69, 254, 9)]
        ));
        // 域外查询拒绝接管
        assert_eq!(
            reg.lookup_dns("www.baidu.com", false).await,
            DnsLookup::OutsideZone
        );

        // 校外模式（或直连冷却）：返回本地摆渡 IP 127.0.0.1
        reg.update_from_nodes("prod", sample_nodes(RequestAdvice::Proxy))
            .await;
        assert!(matches!(
            reg.lookup_dns("orangepi-1.hub.xjtu.cn", false).await,
            DnsLookup::Resolved { ref ips, .. } if ips == &vec![Ipv4Addr::LOCALHOST]
        ));

        // Host 路由反查节点级与服务级目标
        assert!(matches!(
            reg.resolve_host("orangepi-1.hub.xjtu.cn", Some(8080)).await,
            Some(HostTarget::Node { ref node_id, ref instance })
                if node_id == "orangepi-1" && instance.base_url() == "http://10.69.254.9:8080"
        ));
        assert_eq!(
            reg.resolve_host("community-api.hub.xjtu.cn", None).await,
            Some(HostTarget::Service {
                service_name: "community-api".into()
            })
        );
        assert_eq!(
            reg.resolve_host("hub.xjtu.cn", None).await,
            Some(HostTarget::Apex)
        );
    }
}
