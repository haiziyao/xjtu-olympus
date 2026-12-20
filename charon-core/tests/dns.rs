#![cfg(feature = "dns")]

use charon_core::{DnsResponder, WebZone, WebZones};
use hickory_proto::{
    op::{Message, MessageType, Query, ResponseCode},
    rr::{RData, RecordType, rdata::A},
};
use std::net::Ipv4Addr;

const LAB: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const HUB: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
const TTL: u32 = 37;

fn responder() -> DnsResponder {
    let zones = WebZones::new([
        WebZone::new("lab.test", LAB, ["web"]).unwrap(),
        WebZone::new("hub.test", HUB, ["web"]).unwrap(),
    ])
    .unwrap();
    DnsResponder::new(zones, TTL)
}

fn query(name: &str, kind: RecordType, rd: bool) -> Message {
    let mut request = Message::new();
    request
        .set_id(0x73ca)
        .set_recursion_desired(rd)
        .add_query(Query::query(name.parse().unwrap(), kind));
    request
}

fn exchange(server: &DnsResponder, request: Message) -> Message {
    let reply = server.respond(&request.to_vec().unwrap()).unwrap();
    let response = Message::from_vec(&reply).unwrap();
    assert_eq!(response.message_type(), MessageType::Response);
    assert_eq!(response.id(), request.id());
    assert_eq!(response.queries(), request.queries());
    assert_eq!(response.recursion_desired(), request.recursion_desired());
    assert!(!response.recursion_available());
    response
}

#[test]
fn same_service_in_two_zones_uses_each_zones_address() {
    let server = responder();
    for (host, address, rd) in [("WEB.lab.test.", LAB, true), ("web.hub.test.", HUB, false)] {
        let response = exchange(&server, query(host, RecordType::A, rd));
        assert!(response.authoritative());
        assert_eq!(response.response_code(), ResponseCode::NoError);
        assert_eq!(response.answers().len(), 1);
        let answer = &response.answers()[0];
        assert_eq!(answer.name(), response.queries()[0].name());
        assert_eq!(answer.ttl(), TTL);
        assert_eq!(answer.data(), &RData::A(A(address)));
    }
}

#[test]
fn distinguishes_no_data_unknown_service_and_foreign_zone() {
    let server = responder();
    for (host, kind, code, aa) in [
        (
            "web.lab.test.",
            RecordType::AAAA,
            ResponseCode::NoError,
            true,
        ),
        ("lab.test.", RecordType::A, ResponseCode::NoError, true),
        ("no.lab.test.", RecordType::A, ResponseCode::NXDomain, true),
        (
            "web.notlab.test.",
            RecordType::A,
            ResponseCode::Refused,
            false,
        ),
    ] {
        let response = exchange(&server, query(host, kind, true));
        assert_eq!(response.response_code(), code, "{host}");
        assert_eq!(response.authoritative(), aa, "{host}");
        assert!(response.answers().is_empty(), "{host}");
    }
}

#[test]
fn ignores_replies_and_truncated_queries() {
    let server = responder();
    let packet = query("web.lab.test.", RecordType::A, false)
        .to_vec()
        .unwrap();
    let reply = server.respond(&packet).unwrap();
    assert!(server.respond(&reply).is_none());
    for len in 0..packet.len() {
        assert!(server.respond(&packet[..len]).is_none(), "length {len}");
    }
}

#[test]
fn answer_uses_the_closest_zone_for_negative_records() {
    let zones = WebZones::new([
        WebZone::new("hub.test", HUB, ["lab"]).unwrap(),
        WebZone::new("lab.hub.test", LAB, ["web"]).unwrap(),
    ])
    .unwrap();
    let server = DnsResponder::new(zones, TTL);
    for host in ["lab.hub.test.", "missing.lab.hub.test."] {
        let response = exchange(&server, query(host, RecordType::A, true));
        assert!(response.answers().is_empty());
        let soa = &response.name_servers()[0];
        assert_eq!(soa.name().to_ascii(), "lab.hub.test.");
        assert_eq!(soa.record_type(), RecordType::SOA);
        assert_eq!(soa.ttl(), 0);
    }
    let apex = exchange(&server, query("LAB.hub.test.", RecordType::SOA, true));
    assert_eq!(apex.answers()[0].record_type(), RecordType::SOA);
}

#[test]
fn handles_edns_version_and_rejects_trailing_bytes() {
    let server = responder();
    for version in [0, 1] {
        let mut request = query("web.lab.test.", RecordType::A, false);
        let mut opt = hickory_proto::op::Edns::new();
        opt.set_version(version);
        request.set_edns(opt);
        let mut extra = request.to_vec().unwrap();
        extra.push(0);
        assert!(server.respond(&extra).is_none());
        let response = exchange(&server, request);
        assert_eq!(response.extensions().as_ref().unwrap().version(), 0);
        assert_eq!(
            u16::from(response.response_code()),
            if version == 0 { 0 } else { 16 }
        );
    }
}

#[test]
fn malformed_question_count_and_non_internet_class_do_not_resolve() {
    let server = responder();
    let mut request = query("web.lab.test.", RecordType::A, true);
    request.queries_mut()[0].set_query_class(hickory_proto::rr::DNSClass::CH);
    let response = exchange(&server, request.clone());
    assert_eq!(response.response_code(), ResponseCode::Refused);
    assert!(response.answers().is_empty());
    let mut packet = request.to_vec().unwrap();
    packet[4..6].copy_from_slice(&u16::MAX.to_be_bytes());
    let response = Message::from_vec(&server.respond(&packet).unwrap()).unwrap();
    assert_eq!(response.response_code(), ResponseCode::FormErr);
    assert!(response.answers().is_empty());
}

#[test]
fn live_snapshot_removes_service_without_rebinding() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let online = Arc::new(AtomicBool::new(true));
    let visible = online.clone();
    let server = DnsResponder::live(
        move || {
            let names = visible.load(Ordering::SeqCst).then_some("web");
            Arc::new(WebZones::new([WebZone::new("hub.test", HUB, names).unwrap()]).unwrap())
        },
        0,
    );
    let request = || query("web.hub.test.", RecordType::A, false);
    assert_eq!(exchange(&server, request()).answers().len(), 1);
    online.store(false, Ordering::SeqCst);
    assert_eq!(
        exchange(&server, request()).response_code(),
        ResponseCode::NXDomain
    );
}
