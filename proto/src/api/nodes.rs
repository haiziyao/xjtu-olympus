use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::types::{GroupName, LocalService, NodeId, RequestAdvice};

/// 在线节点列表查询参数（GET /api/v1/nodes）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodesQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupName>,
}

/// 单个在线节点摘要（运维观测）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSummary {
    #[serde(default)]
    pub group: GroupName,
    pub node_id: NodeId,
    pub campus_ip: IpAddr,
    pub services: Vec<LocalService>,
    pub last_seen_secs_ago: u64,
}

/// 在线节点列表与目录快照响应（GET /api/v1/nodes，支持 ETag/304）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodesResponse {
    #[serde(default)]
    pub revision: u64,
    /// 原字段带 #[serde(default)]，而 IpAddr 没有 Default，改为 Option<IpAddr>：
    /// 省略/null -> None；合法 IP -> Some(ip)；乱填字符串 -> 反序列化报错
    #[serde(default)]
    pub client_ip: Option<IpAddr>,
    #[serde(default)]
    pub request_advice: RequestAdvice,
    #[serde(default)]
    pub ttl: u64,
    pub nodes: Vec<NodeSummary>,
}
