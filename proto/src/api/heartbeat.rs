use std::collections::HashSet;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::types::{GroupName, LocalService, NodeId, ServiceName};

/// 单节点单次心跳允许上报的最大服务数，防异常/恶意上报打爆内存
pub const MAX_SERVICES_PER_NODE: usize = 128;

/// 心跳服务列表校验错误
#[derive(Debug, Error, PartialEq, Eq)]
pub enum HeartbeatError {
    #[error("length is greater than {max}")]
    TooManyServices { actual: usize, max: usize },
    #[error("duplicate service_name: {0}")]
    DuplicateService(ServiceName),
}

/// 节点心跳请求（hermes -> atlas）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    #[serde(default)]
    pub group: GroupName,
    pub node_id: NodeId,
    pub campus_ip: IpAddr,
    pub services: Vec<LocalService>,
    pub timestamp: u64,
}

impl HeartbeatRequest {
    /// 检查服务数量上限和同一节点内的服务名唯一性。
    pub fn validate(&self) -> Result<(), HeartbeatError> {
        let actual = self.services.len();
        if actual > MAX_SERVICES_PER_NODE {
            return Err(HeartbeatError::TooManyServices {
                actual,
                max: MAX_SERVICES_PER_NODE,
            });
        }

        let mut seen = HashSet::with_capacity(actual);
        for service in &self.services {
            if !seen.insert(&service.service_name) {
                return Err(HeartbeatError::DuplicateService(
                    service.service_name.clone(),
                ));
            }
        }
        Ok(())
    }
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
    #[serde(default)]
    pub group: GroupName,
    pub node_id: NodeId,
}

/// 节点主动注销响应（atlas -> hermes）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeregisterResponse {
    pub ok: bool,
}
