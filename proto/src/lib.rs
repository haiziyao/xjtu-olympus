use std::fmt;

use serde::{Deserialize, Serialize};

pub const PATH_HEARTBEAT: &str = "/api/v1/heartbeat";
pub const PATH_DEREGISTER: &str = "/api/v1/deregister";
pub const PATH_ROUTE: &str = "/api/v1/route";
pub const PATH_NODES: &str = "/api/v1/nodes";
pub const PATH_CATALOG: &str = "/api/v1/catalog";

/// 服务注册 / 注销 / 运维接口识别与过滤请求头
pub const HEADER_ATLAS_SECRET: &str = "X-XJTU-Atlas-Secret";

/// 默认分组名（未显式指定 group 时自动归入 "test" 组）
pub const DEFAULT_GROUP: &str = "test";

pub fn default_group() -> String {
    DEFAULT_GROUP.to_string()
}

/// 请求协议
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Http,
    Https,
    Tcp,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Tcp => "tcp",
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 云端给消费端的请求方式建议
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAdvice {
    /// 建议先尝试校内直连
    Direct,
    /// 建议直接走代理（WebVPN）
    Proxy,
}

/// hermes 上报的本机单个服务实例
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalService {
    pub service_name: String,
    pub protocol: Protocol,
    pub port: u16,
    pub healthy: bool,
}

/// 节点心跳请求（hermes -> atlas）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    #[serde(default = "default_group")]
    pub group: String,
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
    pub timestamp: u64,
}

/// 节点心跳响应（atlas -> hermes）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub ok: bool,
    /// 租期（秒），超过该时间未续租将被摘除
    pub ttl: u64,
}

/// 节点主动注销请求（hermes 正常退出时 -> atlas）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeregisterRequest {
    #[serde(default = "default_group")]
    pub group: String,
    pub node_id: String,
}

/// 节点主动注销响应（atlas -> hermes）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeregisterResponse {
    pub ok: bool,
}

/// 某个服务的单个可用实例
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInstance {
    pub node_id: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
}

impl ServiceInstance {
    /// 拼装基础访问地址，例如 "http://10.69.254.9:8080"
    pub fn base_url(&self) -> String {
        format!("{}://{}:{}", self.protocol, self.host, self.port)
    }
}

/// 路由查询响应（atlas -> charon）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteResponse {
    #[serde(default = "default_group")]
    pub group: String,
    pub service_name: String,
    pub client_ip: String,
    pub request_advice: RequestAdvice,
    pub instances: Vec<ServiceInstance>,
}

/// 单个在线节点摘要（运维观测）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSummary {
    #[serde(default = "default_group")]
    pub group: String,
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
    pub last_seen_secs_ago: u64,
}

/// 全部在线节点列表响应（GET /api/v1/nodes）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodesResponse {
    pub nodes: Vec<NodeSummary>,
}

/// 面向客户端 DNS/路由同步的只读节点条目（GET /api/v1/catalog）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogNode {
    pub node_id: String,
    pub campus_ip: String,
    pub services: Vec<LocalService>,
}

/// 面向客户端的分组目录快照响应（GET /api/v1/catalog?group=...）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogResponse {
    #[serde(default = "default_group")]
    pub group: String,
    pub revision: u64,
    pub client_ip: String,
    pub request_advice: RequestAdvice,
    pub ttl: u64,
    pub nodes: Vec<CatalogNode>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_round_trip_and_default_group() {
        let req = HeartbeatRequest {
            group: "prod".into(),
            node_id: "orangepi-1".into(),
            campus_ip: "10.69.254.9".into(),
            services: vec![LocalService {
                service_name: "community-api".into(),
                protocol: Protocol::Http,
                port: 8080,
                healthy: true,
            }],
            timestamp: 1_797_192_000,
        };

        let json = serde_json::to_string(&req).expect("serialize heartbeat");
        assert!(json.contains("\"protocol\":\"http\""));
        assert!(json.contains("\"group\":\"prod\""));

        let decoded: HeartbeatRequest = serde_json::from_str(&json).expect("deserialize heartbeat");
        assert_eq!(decoded, req);

        // 省略 group 字段时应自动回落为 DEFAULT_GROUP ("test")
        let minimal_json = r#"{
            "node_id": "orangepi-1",
            "campus_ip": "10.69.254.9",
            "services": [],
            "timestamp": 1797192000
        }"#;
        let with_default: HeartbeatRequest =
            serde_json::from_str(minimal_json).expect("deserialize without group");
        assert_eq!(with_default.group, DEFAULT_GROUP);

        let resp = HeartbeatResponse { ok: true, ttl: 45 };
        let resp_json = serde_json::to_string(&resp).expect("serialize response");
        assert!(resp_json.contains("\"ttl\":45"));
    }

    #[test]
    fn deregister_round_trip_and_default_group() {
        let raw = r#"{"node_id":"orangepi-1"}"#;
        let req: DeregisterRequest = serde_json::from_str(raw).expect("deserialize deregister");
        assert_eq!(req.group, DEFAULT_GROUP);
        assert_eq!(req.node_id, "orangepi-1");

        let resp = DeregisterResponse { ok: true };
        let json = serde_json::to_string(&resp).expect("serialize deregister response");
        let decoded: DeregisterResponse =
            serde_json::from_str(&json).expect("deserialize deregister response");
        assert_eq!(decoded, resp);
    }

    #[test]
    fn route_response_format_and_base_url() {
        let instance = ServiceInstance {
            node_id: "orangepi-1".into(),
            protocol: Protocol::Http,
            host: "10.69.254.9".into(),
            port: 8080,
        };
        assert_eq!(instance.base_url(), "http://10.69.254.9:8080");

        let route = RouteResponse {
            group: default_group(),
            service_name: "community-api".into(),
            client_ip: "202.117.12.34".into(),
            request_advice: RequestAdvice::Proxy,
            instances: vec![instance],
        };

        let json = serde_json::to_string(&route).expect("serialize route");
        assert!(json.contains("\"group\":\"test\""));
        assert!(json.contains("\"request_advice\":\"proxy\""));
        assert!(json.contains("\"protocol\":\"http\""));

        let decoded: RouteResponse = serde_json::from_str(&json).expect("deserialize route");
        assert_eq!(decoded, route);
    }

    #[test]
    fn nodes_response_round_trip() {
        let resp = NodesResponse {
            nodes: vec![NodeSummary {
                group: "prod".into(),
                node_id: "orangepi-1".into(),
                campus_ip: "10.69.254.9".into(),
                services: vec![LocalService {
                    service_name: "community-api".into(),
                    protocol: Protocol::Https,
                    port: 443,
                    healthy: true,
                }],
                last_seen_secs_ago: 3,
            }],
        };

        let json = serde_json::to_string(&resp).expect("serialize nodes");
        assert!(json.contains("\"protocol\":\"https\""));

        let decoded: NodesResponse = serde_json::from_str(&json).expect("deserialize nodes");
        assert_eq!(decoded, resp);

        let tcp_svc = ServiceInstance {
            node_id: "orangepi-1".into(),
            protocol: Protocol::Tcp,
            host: "10.69.254.9".into(),
            port: 3306,
        };
        assert_eq!(tcp_svc.base_url(), "tcp://10.69.254.9:3306");
    }
}
