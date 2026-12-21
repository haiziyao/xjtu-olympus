//! Per-proxy reachability state. No address lookup or network switch requires Atlas.
use charon_core::atlas::Endpoint;
use std::{
    collections::BTreeMap,
    net::{IpAddr, UdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use xjtu_login_core::{AccessMode, AccessPolicy, AccountContext};

const COOLDOWN: Duration = Duration::from_secs(30);
const SAMPLE: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct Selector(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    route: Option<(Instant, Option<IpAddr>)>,
    failed: BTreeMap<Endpoint, Instant>,
}

impl State {
    fn observe(&mut self, now: Instant, source: Option<IpAddr>) -> bool {
        let changed = self.route.is_some_and(|(_, previous)| previous != source);
        self.route = Some((now, source));
        if changed {
            self.failed.clear();
        } else {
            self.failed.retain(|_, deadline| *deadline > now);
        }
        changed
    }

    fn cooling(&self, endpoint: Endpoint, now: Instant) -> bool {
        self.failed
            .get(&endpoint)
            .is_some_and(|deadline| *deadline > now)
    }
}

// UDP connect selects a local source address without sending a datagram.
// A stable destination avoids switching back and forth on split routes.
fn local_source() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.0.0.1:443").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

impl Selector {
    pub async fn direct(&self, ctx: &AccountContext, endpoint: Endpoint) -> bool {
        let mut state = self.0.lock().await;
        let now = Instant::now();
        if state
            .route
            .is_none_or(|(last, _)| now.duration_since(last) >= SAMPLE)
            && state.observe(now, local_source())
        {
            ctx.invalidate_network_probe().await;
        }
        if state.cooling(endpoint, now) {
            return false;
        }
        drop(state);
        // Login Core coalesces concurrent anonymous checks and caches for 60s.
        matches!(
            ctx.campus_mode(AccessPolicy::Auto).await,
            Ok(AccessMode::Direct)
        )
    }

    pub async fn failed_direct(&self, endpoint: Endpoint) {
        self.0
            .lock()
            .await
            .failed
            .insert(endpoint, Instant::now() + COOLDOWN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cooldown_is_per_endpoint_and_reset_on_network_change() {
        let a = Endpoint {
            addr: "10.0.0.5:80".parse().unwrap(),
            https: false,
        };
        let b = Endpoint {
            addr: "10.0.0.5:8080".parse().unwrap(),
            ..a
        };
        let selector = Selector::default();
        let ip = Some("192.168.1.2".parse().unwrap());
        assert!(!selector.0.lock().await.observe(Instant::now(), ip));
        selector.failed_direct(a).await;
        let now = Instant::now();
        let mut state = selector.0.lock().await;
        assert!(!state.observe(now, ip));
        assert!(state.cooling(a, now));
        assert!(!state.cooling(b, now));
        assert!(!state.cooling(a, now + COOLDOWN));
        assert!(state.observe(now, Some("192.168.2.3".parse().unwrap())));
        assert!(!state.cooling(a, now));
    }
}
