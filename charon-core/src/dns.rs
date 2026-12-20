use hickory_proto::{
    op::{Edns, Header, Message, MessageType, OpCode, Query, ResponseCode},
    rr::{
        DNSClass, Name, RData, Record, RecordType,
        rdata::{A, SOA},
    },
    serialize::binary::{BinDecodable, BinDecoder},
};

use crate::{Lookup, WebZones};

/// 本地私有域的权威应答器。只处理内存中的 DNS 消息，不监听端口或递归查询。
pub struct DnsResponder {
    zones: Box<dyn Fn() -> std::sync::Arc<WebZones> + Send + Sync>,
    ttl_secs: u32,
}

impl DnsResponder {
    /// 使用一份不可变域名快照。传入 0 可禁用 A 记录缓存。
    pub fn new(zones: WebZones, ttl_secs: u32) -> Self {
        let zones = std::sync::Arc::new(zones);
        Self::live(move || zones.clone(), ttl_secs)
    }

    /// 每次查询只取一次当前快照。回调应只读取本地状态，不发起网络请求。
    pub fn live(
        zones: impl Fn() -> std::sync::Arc<WebZones> + Send + Sync + 'static,
        ttl_secs: u32,
    ) -> Self {
        Self {
            zones: Box::new(zones),
            ttl_secs,
        }
    }

    /// 接收单条 DNS 消息（无 TCP 长度前缀），返回编码后的应答。
    /// 对收到的响应、截断包或无法完整解析的消息返回 `None`。
    /// 域外查询返回 REFUSED，不转发到其他解析器。
    pub fn respond(&self, packet: &[u8]) -> Option<Vec<u8>> {
        if packet.len() > u16::MAX as usize {
            return None;
        }
        let mut decoder = BinDecoder::new(packet);
        let header = Header::read(&mut decoder).ok()?;
        if header.message_type() != MessageType::Query || header.truncated() {
            return None;
        }
        let mut reply = Message::new();
        reply.set_header(Header::response_from_request(&header));
        // 先限制条目数，避免按未验证的计数字段分配内存。只接受单问题和可选 OPT。
        if header.op_code() != OpCode::Query {
            reply.set_response_code(ResponseCode::NotImp);
        } else if header.query_count() != 1
            || header.answer_count() != 0
            || header.name_server_count() != 0
            || header.additional_count() > 1
        {
            reply.set_response_code(ResponseCode::FormErr);
        } else {
            let query = Query::read(&mut decoder).ok()?;
            let mut unsupported_version = false;
            if header.additional_count() == 1 {
                let opt = Record::read(&mut decoder).ok()?;
                if opt.record_type() != RecordType::OPT || !opt.name().is_root() {
                    return None;
                }
                // 仅协商 EDNS 版本，不能把请求中的选项原样反射给客户端。
                unsupported_version = Edns::from(&opt).version() != 0;
                reply.set_edns(Edns::new());
            }
            if !decoder.is_empty() {
                return None;
            }
            reply.add_query(query.clone());
            if unsupported_version {
                reply.set_response_code(ResponseCode::BADVERS);
            } else {
                self.answer(&query, &mut reply)?;
            }
        }
        reply.to_vec().ok()
    }

    fn answer(&self, query: &Query, reply: &mut Message) -> Option<()> {
        let name = query.name();
        // DNS 标签可包含原始点号；拒绝将一个标签误拆成两个私有域标签。
        if query.query_class() != DNSClass::IN
            || name
                .iter()
                .any(|label| !label.is_ascii() || label.contains(&b'.'))
        {
            reply.set_response_code(ResponseCode::Refused);
            return Some(());
        }
        let host = name.to_ascii();
        let zones = (self.zones)();
        let Some(zone) = zones.zone_for(&host) else {
            reply.set_response_code(ResponseCode::Refused);
            return Some(());
        };
        reply.set_authoritative(true);
        let apex = Name::from_ascii(format!("{}.", zone.suffix())).ok()?;
        match zone.lookup(&host) {
            Lookup::Web { address, .. } if query.query_type() == RecordType::A => {
                reply.add_answer(Record::from_rdata(
                    name.clone(),
                    self.ttl_secs,
                    RData::A(A(address)),
                ));
                return Some(());
            }
            Lookup::UnknownService if name != &apex => {
                reply.set_response_code(ResponseCode::NXDomain);
            }
            _ => {}
        }
        // 根域存在但没有服务地址。负应答不缓存，服务上线后可以立即重查。
        let soa = SOA::new(
            Name::from_ascii("localhost.").ok()?,
            Name::from_ascii("hostmaster.localhost.").ok()?,
            1,
            60,
            30,
            300,
            0,
        );
        let record = Record::from_rdata(apex.clone(), 0, RData::SOA(soa));
        if name == &apex && query.query_type() == RecordType::SOA {
            reply.add_answer(record);
        } else {
            reply.add_name_server(record);
        }
        Some(())
    }
}
