use charon_core::{Lookup, WebZone, WebZones, ZoneError};
use std::net::Ipv4Addr;

const FIRST: Ipv4Addr = Ipv4Addr::LOCALHOST;
const SECOND: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

#[test]
fn independent_zones_can_share_service_names() {
    let zones = WebZones::new([
        WebZone::new("lab.test", FIRST, ["web"]).unwrap(),
        WebZone::new("Hub.Test.", SECOND, ["web"]).unwrap(),
    ])
    .unwrap();
    for (host, address) in [("web.lab.test", FIRST), ("WEB.HUB.TEST.", SECOND)] {
        assert_eq!(
            zones.lookup(host),
            Lookup::Web {
                service: "web",
                address
            }
        );
    }
    for host in [
        "web.otherhub.test",
        "web.hub.test..",
        "web.hub.test.invalid",
        ".",
    ] {
        assert!(zones.zone_for(host).is_none());
        assert_eq!(zones.lookup(host), Lookup::OutsideZone);
    }
}

#[test]
fn child_zone_owns_its_apex_even_when_parent_has_a_matching_service() {
    let parent = WebZone::new("hub.test", FIRST, ["lab"]).unwrap();
    let child = WebZone::new("Lab.Hub.Test.", SECOND, ["api"]).unwrap();
    for pair in [[parent.clone(), child.clone()], [child, parent]] {
        let zones = WebZones::new(pair).unwrap();
        for host in ["lab.hub.test", "missing.LAB.HUB.test."] {
            assert_eq!(zones.zone_for(host).unwrap().suffix(), "lab.hub.test");
            assert_eq!(zones.lookup(host), Lookup::UnknownService);
        }
        assert_eq!(
            zones.lookup("API.lab.hub.test"),
            Lookup::Web {
                service: "api",
                address: SECOND
            }
        );
    }
}

#[test]
fn duplicate_zones_are_rejected_and_empty_catalog_matches_nothing() {
    let zones = WebZones::new([
        WebZone::new("Lab.Test", FIRST, ["web"]).unwrap(),
        WebZone::new("lab.test.", SECOND, ["api"]).unwrap(),
    ]);
    assert_eq!(zones.unwrap_err(), ZoneError::DuplicateZone);
    assert_eq!(
        WebZones::new([]).unwrap().lookup("web.lab.test"),
        Lookup::OutsideZone
    );
}
