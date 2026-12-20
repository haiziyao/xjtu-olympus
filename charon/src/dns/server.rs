use std::net::SocketAddr;
use std::str::FromStr;

use hickory_proto::op::{Header, Message, MessageType, OpCode, ResponseCode};
use hickory_proto::rr::rdata::{A, SOA, SRV, TXT};
use hickory_proto::rr::{Name, RData, Record, RecordType};
use hickory_proto::serialize::binary::{BinDecodable, BinEncodable};
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::client::CharonClient;
use crate::dns::registry::{DnsLookup, DynamicDnsRegistry};
use crate::error::CharonError;

/// 极简权威私有 DNS 服务端（只应答指定命名空间，域外一律 REFUSED，绝不递归公网）
pub struct PrivateDnsServer {
    bind_addr: SocketAddr,
    ttl_secs: u32,
    registry: DynamicDnsRegistry,
    client: CharonClient,
}

impl PrivateDnsServer {
    pub fn new(
        bind_addr: SocketAddr,
        ttl_secs: u32,
        registry: DynamicDnsRegistry,
        client: CharonClient,
    ) -> Self {
        Self {
            bind_addr,
            ttl_secs,
            registry,
            client,
        }
    }

    pub async fn run_until_shutdown(
        self,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), CharonError> {
        let socket = UdpSocket::bind(self.bind_addr)
            .await
            .map_err(|e| CharonError::Dns(format!("绑定私有 DNS 监听地址 {} 失败: {e}", self.bind_addr)))?;
        self.run_with_socket(socket, shutdown).await
    }

    pub async fn run_with_socket(
        self,
        socket: UdpSocket,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), CharonError> {
        let local_addr = socket.local_addr().unwrap_or(self.bind_addr);
        info!(
            listen = %local_addr,
            zone = %self.registry.zone(),
            "Charon 私有 Split DNS 服务已启动"
        );

        let mut buf = [0u8; 4096];
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                recv = socket.recv_from(&mut buf) => {
                    let (len, peer) = match recv {
                        Ok(v) => v,
                        Err(err) => {
                            warn!(error = %err, "接收 DNS UDP 报文失败");
                            continue;
                        }
                    };
                    let packet = &buf[..len];
                    if let Some(reply) = self.handle_packet(packet).await
                        && let Err(err) = socket.send_to(&reply, peer).await
                    {
                        debug!(peer = %peer, error = %err, "发送 DNS 响应失败");
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn handle_packet(&self, packet: &[u8]) -> Option<Vec<u8>> {
        let req = Message::from_bytes(packet).ok()?;
        let mut resp = Message::new();

        let mut header = Header::response_from_request(req.header());
        header.set_message_type(MessageType::Response);
        header.set_authoritative(true);
        header.set_recursion_available(false);

        if req.op_code() != OpCode::Query {
            header.set_response_code(ResponseCode::NotImp);
            resp.set_header(header);
            return resp.to_bytes().ok();
        }

        let Some(query) = req.queries().first().cloned() else {
            header.set_response_code(ResponseCode::FormErr);
            resp.set_header(header);
            return resp.to_bytes().ok();
        };

        resp.add_query(query.clone());
        let qname = query.name().to_utf8();
        let qtype = query.query_type();
        let cooled = self.client.is_direct_cooled_down().await;

        match self.registry.lookup_dns(&qname, cooled).await {
            DnsLookup::OutsideZone => {
                header.set_response_code(ResponseCode::Refused);
                resp.set_header(header);
            }
            DnsLookup::NotFound => {
                header.set_response_code(ResponseCode::NXDomain);
                resp.set_header(header);
                if let Some(soa) = self.synthetic_soa() {
                    resp.add_name_server(soa);
                }
            }
            DnsLookup::Resolved { ips, txt, srvs } => {
                header.set_response_code(ResponseCode::NoError);
                resp.set_header(header);

                match qtype {
                    RecordType::A | RecordType::ANY => {
                        for ip in ips {
                            resp.add_answer(Record::from_rdata(
                                query.name().clone(),
                                self.ttl_secs,
                                RData::A(A(ip)),
                            ));
                        }
                    }
                    // 对已知域名的 AAAA 返回 NOERROR + 空记录（NODATA），避免 Happy Eyeballs 误判
                    RecordType::AAAA => {}
                    RecordType::TXT => {
                        resp.add_answer(Record::from_rdata(
                            query.name().clone(),
                            self.ttl_secs,
                            RData::TXT(TXT::new(vec![txt])),
                        ));
                    }
                    RecordType::SRV => {
                        for (port, target) in srvs {
                            if let Ok(target_name) = Name::from_str(&format!("{target}.")) {
                                resp.add_answer(Record::from_rdata(
                                    query.name().clone(),
                                    self.ttl_secs,
                                    RData::SRV(SRV::new(10, 10, port, target_name)),
                                ));
                            }
                        }
                    }
                    RecordType::SOA => {
                        if let Some(soa) = self.synthetic_soa() {
                            resp.add_answer(soa);
                        }
                    }
                    _ => {}
                }
            }
        }

        resp.to_bytes().ok()
    }

    fn synthetic_soa(&self) -> Option<Record> {
        let zone_fqdn = format!("{}.", self.registry.zone());
        let zone_name = Name::from_str(&zone_fqdn).ok()?;
        let mname = Name::from_str(&format!("ns.{zone_fqdn}")).ok()?;
        let rname = Name::from_str(&format!("hostmaster.{zone_fqdn}")).ok()?;
        Some(Record::from_rdata(
            zone_name,
            5,
            RData::SOA(SOA::new(mname, rname, 1, 60, 15, 300, 5)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CharonConfig;
    use hickory_proto::op::Query;
    use proto::{LocalService, NodeSummary, NodesResponse, Protocol, RequestAdvice};
    use std::net::Ipv4Addr;
    use std::time::Duration;

    fn build_query(name: &str, rtype: RecordType) -> Vec<u8> {
        let mut msg = Message::new();
        msg.set_id(0x1234)
            .set_message_type(MessageType::Query)
            .set_op_code(OpCode::Query)
            .set_recursion_desired(true);
        msg.add_query(Query::query(Name::from_str(name).unwrap(), rtype));
        msg.to_bytes().unwrap()
    }

    #[tokio::test]
    async fn answers_private_zone_nodata_for_aaaa_and_refuses_outside() {
        let reg = DynamicDnsRegistry::new(
            "hub.xjtu.cn",
            Ipv4Addr::LOCALHOST,
            Duration::from_secs(180),
        );
        reg.update_from_nodes(
            "prod",
            NodesResponse {
                revision: 1,
                client_ip: Some("202.117.1.1".parse().unwrap()),
                request_advice: RequestAdvice::Direct,
                ttl: 45,
                nodes: vec![NodeSummary {
                    group: "prod".parse().unwrap(),
                    node_id: "orangepi-1".parse().unwrap(),
                    campus_ip: "10.69.254.9".parse().unwrap(),
                    services: vec![LocalService {
                        service_name: "community-api".parse().unwrap(),
                        protocol: Protocol::Http,
                        port: proto::ServicePort::try_new(8080).unwrap(),
                        healthy: true,
                    }],
                    last_seen_secs_ago: 1,
                }],
            },
        )
        .await;

        let client = CharonClient::new(CharonConfig::default()).unwrap();
        let server = PrivateDnsServer::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            15,
            reg,
            client,
        );

        // 1. A 记录命中
        let raw_a = server
            .handle_packet(&build_query("orangepi-1.hub.xjtu.cn.", RecordType::A))
            .await
            .unwrap();
        let resp_a = Message::from_bytes(&raw_a).unwrap();
        assert_eq!(resp_a.response_code(), ResponseCode::NoError);
        assert_eq!(resp_a.answers().len(), 1);
        assert_eq!(
            resp_a.answers()[0].data(),
            &RData::A(A(Ipv4Addr::new(10, 69, 254, 9)))
        );

        // 2. AAAA 返回 NOERROR + 空记录 (NODATA)
        let raw_aaaa = server
            .handle_packet(&build_query("orangepi-1.hub.xjtu.cn.", RecordType::AAAA))
            .await
            .unwrap();
        let resp_aaaa = Message::from_bytes(&raw_aaaa).unwrap();
        assert_eq!(resp_aaaa.response_code(), ResponseCode::NoError);
        assert!(resp_aaaa.answers().is_empty());

        // 3. 域外域名一律 REFUSED
        let raw_out = server
            .handle_packet(&build_query("baidu.com.", RecordType::A))
            .await
            .unwrap();
        let resp_out = Message::from_bytes(&raw_out).unwrap();
        assert_eq!(resp_out.response_code(), ResponseCode::Refused);

        // 4. 域内未知子域返回 NXDOMAIN
        let raw_nx = server
            .handle_packet(&build_query("unknown.hub.xjtu.cn.", RecordType::A))
            .await
            .unwrap();
        let resp_nx = Message::from_bytes(&raw_nx).unwrap();
        assert_eq!(resp_nx.response_code(), ResponseCode::NXDomain);
    }
}
