use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::types::{GroupName, NodeId, Protocol, RequestAdvice, ServiceName, ServicePort};

/// 路由查询参数（GET /api/v1/route）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteQuery {
    pub service: ServiceName,
    #[serde(default)]
    pub group: GroupName,
}

/// 某个服务的单个可用实例
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInstance {
    pub node_id: NodeId,
    pub protocol: Protocol,
    pub host: IpAddr,
    pub port: ServicePort,
}

impl ServiceInstance {
    /// 拼装基础访问地址，例如 "http://10.69.254.9:8080"
    /// 通过 SocketAddr 格式化，IPv6 会自动加上方括号 "[::1]:8080"
    pub fn base_url(&self) -> String {
        let addr = SocketAddr::new(self.host, self.port.into_inner());
        format!("{}://{}", self.protocol, addr)
    }
}

/// 路由查询响应（atlas -> charon）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteResponse {
    #[serde(default)]
    pub group: GroupName,
    pub service_name: ServiceName,
    pub client_ip: IpAddr,
    pub request_advice: RequestAdvice,
    pub instances: Vec<ServiceInstance>,
}
