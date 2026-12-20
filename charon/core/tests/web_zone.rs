use charon_core::{Lookup, WebZone};
use std::net::Ipv4Addr;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

#[test]
fn web_services_share_an_address_but_keep_their_identity() {
    let zone = WebZone::new("Hub.XJTU.cn.", LOCAL, ["web", "api"]).unwrap();
    for (host, service) in [("WEB.hub.xjtu.cn", "web"), ("api.HUB.XJTU.CN.", "api")] {
        assert_eq!(
            zone.lookup(host),
            Lookup::Web {
                service,
                address: LOCAL,
            }
        );
    }
}

#[test]
fn independent_zones_cannot_resolve_each_others_services() {
    let campus = WebZone::new("hub.xjtu.cn", LOCAL, ["web"]).unwrap();
    let lab = WebZone::new("lab.test", LOCAL, ["api"]).unwrap();
    assert_eq!(campus.lookup("api.lab.test"), Lookup::OutsideZone);
    assert_eq!(lab.lookup("web.hub.xjtu.cn"), Lookup::OutsideZone);
    assert_eq!(campus.lookup("api.hub.xjtu.cn"), Lookup::UnknownService);
    assert_eq!(lab.lookup("web.lab.test"), Lookup::UnknownService);
}

#[test]
fn only_complete_zone_labels_match() {
    let zone = WebZone::new("hub.xjtu.cn", LOCAL, ["web"]).unwrap();
    for host in [
        "web.otherhub.xjtu.cn",
        "web.hub.xjtu.cn.example",
        "lms.xjtu.edu.cn",
        "jwxt.xjtu.edu.cn",
    ] {
        assert_eq!(zone.lookup(host), Lookup::OutsideZone, "{host}");
    }
    for host in ["hub.xjtu.cn.", "missing.hub.xjtu.cn", "a.web.hub.xjtu.cn"] {
        assert_eq!(zone.lookup(host), Lookup::UnknownService, "{host}");
    }
}
