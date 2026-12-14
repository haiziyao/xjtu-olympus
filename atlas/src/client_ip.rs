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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn classify_campus_and_offcampus_ips() {
        let classifier = CampusClassifier::new(vec!["202.117.0.0/16".parse().unwrap()]);
        assert_eq!(
            classifier.advice("202.117.12.34".parse().unwrap()),
            RequestAdvice::Direct
        );
        assert_eq!(
            classifier.advice("::ffff:202.117.12.34".parse().unwrap()),
            RequestAdvice::Direct
        );
        assert_eq!(
            classifier.advice("113.140.1.1".parse().unwrap()),
            RequestAdvice::Proxy
        );
    }

    #[test]
    fn extract_ip_respects_trust_proxy_headers() {
        let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("202.117.12.34"));
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 10.0.0.1"),
        );

        assert_eq!(
            extract_client_ip(&headers, peer, true),
            "202.117.12.34".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            extract_client_ip(&headers, peer, false),
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );

        headers.remove("x-real-ip");
        assert_eq!(
            extract_client_ip(&headers, peer, true),
            "1.2.3.4".parse::<IpAddr>().unwrap()
        );
    }
}


