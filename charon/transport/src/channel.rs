//! Atlas 只提供目标地址。每个代理按实际端点记住通道，不推断全局校园网状态。
use charon_core::atlas::Endpoint;
use std::{
    collections::BTreeMap,
    net::{IpAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::Instant,
};
use xjtu_login_core::AccountContext;

const COOLDOWN: Duration = Duration::from_secs(30);
const SAMPLE: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct Selector(Arc<Mutex<State>>);

#[derive(Clone, Copy, Default)]
enum History {
    #[default]
    Unknown,
    Direct(Instant),
    Cooling(Instant),
}

impl History {
    fn current(self, now: Instant) -> Self {
        match self {
            Self::Cooling(until) | Self::Direct(until) if until <= now => Self::Unknown,
            _ => self,
        }
    }
}

type Slot = Arc<Mutex<History>>;

#[derive(Default)]
struct State {
    route: Option<(Instant, Option<IpAddr>)>,
    endpoints: BTreeMap<Endpoint, Slot>,
}

impl State {
    fn observe(&mut self, now: Instant, source: Option<IpAddr>) -> bool {
        let changed = self.route.is_some_and(|(_, previous)| previous != source);
        self.route = Some((now, source));
        if changed {
            // 在途请求只持有旧槽位，换网后即使迟到也不会污染新网络。
            self.endpoints.clear();
        } else {
            self.endpoints.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot
                        .try_lock()
                        .is_ok_and(|s| !matches!(s.current(now), History::Unknown))
            });
        }
        changed
    }
}

// UDP connect selects a local source address without sending a datagram.
fn local_source() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("10.0.0.1:443").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

pub(super) struct Selection {
    pub direct: bool,
    slot: Slot,
    // 只有首次无正文读取持锁至收到响应头，后续各自转发，不共享响应内容。
    first: Option<OwnedMutexGuard<History>>,
}

impl Selection {
    pub fn first_read(&self) -> bool {
        self.first.is_some()
    }

    pub async fn finish(self, reachable: bool) {
        if !self.direct {
            return;
        }
        let mut slot = match self.first {
            Some(guard) => guard,
            None => self.slot.lock_owned().await,
        };
        let until = Instant::now() + COOLDOWN;
        if !reachable {
            *slot = History::Cooling(until);
        } else if !matches!(slot.current(Instant::now()), History::Cooling(_)) {
            *slot = History::Direct(until);
        }
    }
}

impl Selector {
    pub(super) async fn select(
        &self,
        ctx: &AccountContext,
        endpoint: Endpoint,
        replayable: bool,
    ) -> Selection {
        let slot = {
            let mut state = self.0.lock().await;
            let now = Instant::now();
            if state
                .route
                .is_none_or(|(last, _)| now.duration_since(last) >= SAMPLE)
                && state.observe(now, local_source())
            {
                ctx.clear_route_preferences();
            }
            state.endpoints.entry(endpoint).or_default().clone()
        };
        let guard = slot.clone().lock_owned().await;
        let history = guard.current(Instant::now());
        Selection {
            direct: !matches!(history, History::Cooling(_)),
            slot,
            first: (replayable && matches!(history, History::Unknown)).then_some(guard),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xjtu_login_core::Account;

    fn context() -> AccountContext {
        AccountContext::builder(Account::new("test", "test".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
    }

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
        let ctx = context();
        let selector = Selector::default();
        let first = selector.select(&ctx, a, true).await;
        assert!(first.first_read());
        let waiting = selector.select(&ctx, a, true);
        tokio::pin!(waiting);
        tokio::select! {biased; _=&mut waiting=>panic!("same cold endpoint must wait"),_=tokio::task::yield_now()=>()}
        let other = selector.select(&ctx, b, true).await;
        assert!(other.direct);
        first.finish(false).await;
        assert!(!waiting.await.direct);
        assert!(!selector.select(&ctx, a, false).await.direct);
        assert!(
            selector
                .select(&ctx, Endpoint { https: true, ..a }, true)
                .await
                .direct
        );
        let now = Instant::now();
        let mut state = selector.0.lock().await;
        let ip = Some("192.168.1.2".parse().unwrap());
        state.route = Some((now, ip));
        assert!(!state.observe(now, ip));
        assert!(matches!(
            state.endpoints[&a].lock().await.current(now + COOLDOWN),
            History::Unknown
        ));
        assert!(state.observe(now, Some("192.168.2.3".parse().unwrap())));
        drop(state);
        other.finish(false).await;
        assert!(selector.select(&ctx, a, true).await.direct);
        assert!(selector.select(&ctx, b, true).await.direct);
    }
}
