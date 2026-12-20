use std::net::{IpAddr,SocketAddr};
use std::sync::Arc;

use ipnet::IpNet;
use proto::RequestAdvice;
use axum::http::HeaderMap;




#[derive(Clone)]
pub struct CampusClassifier {
    campus_nets: Arc<Vec<IpNet>>,
}


impl CampusClassifier{
    pub fn new(campus_nets: Vec<IpNet>) -> Self{
        Self { campus_nets: Arc::new(campus_nets) }
    }

    /// 兼容旧客户端的 request_advice 仅反映目录请求的来源，未来可能废弃。
    /// 新客户端独立判断通道，目录有效期与网络切换无关。
    pub fn advice(&self,client_ip:IpAddr) -> RequestAdvice{
        let ip = client_ip.to_canonical();
        let is_campus = self.campus_nets.iter().any(|net| net.contains(&ip));
        if is_campus {return RequestAdvice::Direct};
        RequestAdvice::Proxy
    }
}

/// 提取真实客户端 IP. 
/// TODO: written by AI, I know little
pub fn extract_client_ip(headers: &HeaderMap,
    peer_addr: SocketAddr,trust_proxy_headers: bool,) -> IpAddr {
    
    if !trust_proxy_headers {return peer_addr.ip()};

    if let Some(ip) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return ip;
    }

    if let Some(ip) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return ip;
    }

    peer_addr.ip()
}
