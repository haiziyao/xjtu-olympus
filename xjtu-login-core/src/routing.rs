//! 仅对登记的校园源合并首次连接。缓存不跨账号、不保存路径或响应。
mod warm;
use crate::{AccessMode, AccessPolicy, AccountContext};
use reqwest::{RequestBuilder, Response};
use std::{
    collections::HashMap,
    error::Error,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as Gate, OwnedMutexGuard};
use url::Url;
pub use warm::RouteTarget;

const MAX_AGE: Duration = Duration::from_secs(300);
const TTL: Duration = Duration::from_secs(60);
pub(crate) const CONNECT_LIMIT: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub(crate) struct Routes(Mutex<HashMap<String, Arc<Slot>>>);

#[derive(Default)]
struct Slot {
    anonymous: tokio::sync::OnceCell<reqwest::Client>,
    backup: Mutex<std::sync::Weak<tokio::sync::OnceCell<bool>>>,
    last_check: Mutex<Option<Instant>>,
    preference: Mutex<Option<(Instant, AccessMode)>>,
    cold: Arc<Gate<()>>,
    // 仅共享在途回退，不把网关登录失败记作成功偏好。
    switching: Mutex<std::sync::Weak<()>>,
}

impl Slot {
    fn current(&self) -> Option<AccessMode> {
        self.preference
            .lock()
            .unwrap()
            .filter(|(at, mode)| {
                at.elapsed()
                    < if *mode == AccessMode::WebVpn {
                        MAX_AGE
                    } else {
                        TTL
                    }
            })
            .map(|(_, mode)| mode)
    }
}

impl Routes {
    pub(crate) fn clear(&self) {
        // 在途请求只能更新已脱离的旧槽位。
        self.0.lock().unwrap().clear();
    }
    fn slot(&self, url: &Url) -> Arc<Slot> {
        self.0
            .lock()
            .unwrap()
            .entry(url.origin().ascii_serialization())
            .or_default()
            .clone()
    }
}

impl AccessPolicy {
    pub(crate) fn expected(self, ctx: &AccountContext, url: &Url) -> AccessMode {
        match self.for_origin(url) {
            Self::Direct => AccessMode::Direct,
            Self::WebVpn => AccessMode::WebVpn,
            Self::Auto => ctx
                .routes()
                .slot(url)
                .current()
                .unwrap_or(AccessMode::Direct),
        }
    }

    pub(crate) async fn start(self, ctx: &AccountContext, url: &Url) -> Choice {
        if self.for_origin(url) != Self::Auto {
            return Choice::fixed(self.expected(ctx, url));
        }
        let slot = ctx.routes().slot(url);
        let mut guard = None;
        let mut switching = None;
        let mode = match slot.current() {
            Some(mode) => mode,
            None => {
                let lock = slot.cold.clone().lock_owned().await;
                slot.current().unwrap_or_else(|| {
                    switching = slot.switching.lock().unwrap().upgrade();
                    if switching.is_some() {
                        return AccessMode::WebVpn;
                    }
                    guard = Some(lock);
                    AccessMode::Direct
                })
            }
        };
        let target = RouteTarget::identify(url).expect("受限源必须有固定入口");
        if mode == AccessMode::WebVpn && switching.is_none() {
            slot.refresh(target);
        }
        Choice {
            target: Some(target),
            mode,
            slot: Some(slot),
            guard,
            switching,
            fallback_ready: false,
        }
    }
}

pub(crate) struct Choice {
    target: Option<RouteTarget>,
    pub(crate) mode: AccessMode,
    slot: Option<Arc<Slot>>,
    guard: Option<OwnedMutexGuard<()>>,
    switching: Option<Arc<()>>,
    fallback_ready: bool,
}

impl Choice {
    pub(crate) fn fixed(mode: AccessMode) -> Self {
        Self {
            mode,
            target: None,
            slot: None,
            guard: None,
            switching: None,
            fallback_ready: false,
        }
    }

    pub(crate) fn client<'a>(
        &self,
        route: &'a crate::session::RouteSession,
    ) -> &'a reqwest::Client {
        if self.slot.is_some() && self.mode == AccessMode::Direct {
            route.campus.as_ref().unwrap_or(&route.client)
        } else {
            &route.client
        }
    }

    /// 仅无副作用的入口可与匿名备用检查竞速，不并发执行认证或业务提交。
    pub(crate) async fn send(
        &mut self,
        request: RequestBuilder,
        safe: bool,
    ) -> crate::Result<Response> {
        #[cfg(test)]
        let request = tests::loopback(self.mode, request);
        let result = if safe
            && self.mode == AccessMode::Direct
            && let (Some(slot), Some(target)) = (&self.slot, self.target)
        {
            let Some(result) = slot.race(target, request.send()).await else {
                self.fallback_ready = true;
                return Err(crate::Error::Transport);
            };
            result
        } else {
            request.send().await
        };
        if let Some(slot) = &self.slot {
            match &result {
                Err(e) if self.mode == AccessMode::Direct && unavailable(e) => {
                    self.fallback_ready = true;
                    return Err(crate::Error::Transport);
                }
                Ok(response)
                    if response.status().is_success() || response.status().is_redirection() =>
                {
                    let mut last = slot.preference.lock().unwrap();
                    if self.guard.is_some() || last.is_none_or(|(_, m)| m != self.mode) {
                        *last = Some((Instant::now(), self.mode));
                    }
                }
                Err(e) if unavailable(e) => *slot.preference.lock().unwrap() = None,
                _ => {}
            }
            self.switching = None;
            self.slot = None;
            self.guard = None;
        }
        result.map_err(|_| crate::Error::Transport)
    }

    pub(crate) fn fallback(&mut self) -> bool {
        if !std::mem::take(&mut self.fallback_ready) {
            return false;
        }
        if let Some(slot) = &self.slot {
            let mut active = slot.switching.lock().unwrap();
            let marker = active.upgrade().unwrap_or_default();
            *active = Arc::downgrade(&marker);
            self.switching = Some(marker);
            let mut last = slot.preference.lock().unwrap();
            if matches!(*last, Some((_, AccessMode::Direct))) {
                *last = None;
            }
        }
        self.guard = None;
        self.mode = AccessMode::WebVpn;
        true
    }
}

// is_connect 也包含证书错误；总请求超时、响应解析和不明 I/O 错误均不能换路。
fn unavailable(error: &reqwest::Error) -> bool {
    if !error.is_connect() {
        return false;
    }
    if error.is_timeout() {
        return true;
    }
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            return matches!(
                io.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::TimedOut
            );
        }
        // hyper-util 0.1 的 ConnectError 未公开 DNS 错误类型。
        if cause.to_string() == "dns error" {
            return true;
        }
        source = cause.source();
    }
    false
}

#[cfg(test)]
pub(crate) mod tests;
