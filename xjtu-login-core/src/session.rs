use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use reqwest::Client;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    Direct,
    WebVpn,
}

/// 需要专门处理认证的校园站点。普通自建服务不需要注册。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    Lms,
    LmsNew,
    Jwxt,
}

impl Service {
    /// 按 WebVPN 改写前的目标地址识别站点。URL 解析器已归一化默认端口。
    pub fn for_url(url: &Url) -> Option<Self> {
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        match url.host_str()? {
            "lms.xjtu.edu.cn" | "media.xjtu.edu.cn" => Some(Self::Lms),
            "jwxt.xjtu.edu.cn" => Some(Self::Jwxt),
            "lms-new.xjtu.edu.cn" => Some(Self::LmsNew),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AuthState {
    #[default]
    Uninitialized,
    Authenticated,
    Expired,
}

pub(crate) struct Sessions {
    direct: Mutex<Arc<RouteSession>>,
    webvpn: Mutex<Arc<RouteSession>>,
}

pub(crate) struct RouteSession {
    pub(crate) cas: tokio::sync::Mutex<()>,
    extensions: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    flights: Mutex<HashMap<Option<Service>, Arc<Flight>>>,
    pub(crate) client: Client,
    pub(crate) campus: Option<Client>,
    state: Mutex<SessionState>,
}

impl crate::AccountContext {
    /// 获取本账号、通道、当前会话代内共享的扩展状态与绑定的请求器。
    /// 扩展状态不能持有上下文或请求器，避免循环引用。清理会话会整体替换扩展状态。
    pub fn route_extension<T: Default + Send + Sync + 'static>(
        &self,
        mode: AccessMode,
    ) -> (Arc<T>, crate::Requester) {
        let route = self.route(mode);
        let get = || {
            route
                .extensions
                .lock()
                .expect("扩展锁已中毒")
                .get(&TypeId::of::<T>())
                .cloned()
        };
        let state = get().unwrap_or_else(|| {
            let new = Arc::new(T::default());
            route
                .extensions
                .lock()
                .expect("扩展锁已中毒")
                .entry(TypeId::of::<T>())
                .or_insert(new)
                .clone()
        });
        (
            state.downcast::<T>().expect("扩展类型与键不一致"),
            self.requester().bind(mode, &route),
        )
    }
}

type Flight = tokio::sync::OnceCell<crate::Result<()>>;

struct SessionState {
    channel: ChannelState,
    sites: HashMap<Service, AuthState>,
}

enum ChannelState {
    Direct,
    WebVpn { gateway: AuthState },
}

impl RouteSession {
    pub(crate) fn new(mode: AccessMode, client: Client) -> Self {
        let channel = match mode {
            AccessMode::Direct => ChannelState::Direct,
            AccessMode::WebVpn => ChannelState::WebVpn {
                gateway: AuthState::Uninitialized,
            },
        };
        Self {
            client,
            campus: None,
            cas: tokio::sync::Mutex::new(()),
            extensions: Mutex::new(HashMap::new()),
            flights: Mutex::new(HashMap::new()),
            state: Mutex::new(SessionState {
                channel,
                sites: HashMap::new(),
            }),
        }
    }

    pub(crate) fn status(&self, target: Option<Service>) -> AuthState {
        if let Some(service) = target {
            return self.auth_state(service);
        }
        match self.state.lock().expect("状态锁已中毒").channel {
            ChannelState::WebVpn { gateway } => gateway,
            ChannelState::Direct => unreachable!("直连没有网关"),
        }
    }

    fn update(&self, target: Option<Service>, status: AuthState) {
        let mut state = self.state.lock().expect("状态锁已中毒");
        if let Some(service) = target {
            state.sites.insert(service, status);
        } else if let ChannelState::WebVpn { gateway } = &mut state.channel {
            *gateway = status;
        }
    }

    // 每个认证范围共享一次结果；失败不永久缓存，取消后等待者可以接管初始化。
    pub(crate) async fn ensure<F>(&self, target: Option<Service>, login: F) -> crate::Result<()>
    where
        F: Future<Output = crate::Result<()>>,
    {
        let flight = {
            let mut flights = self.flights.lock().expect("认证锁已中毒");
            if self.status(target) == AuthState::Authenticated {
                return Ok(());
            }
            flights.entry(target).or_default().clone()
        };
        let result = flight
            .get_or_init(|| async {
                let result = login.await;
                if result.is_ok() {
                    self.update(target, AuthState::Authenticated);
                }
                result
            })
            .await
            .clone();
        if result.is_err() {
            let mut flights = self.flights.lock().expect("认证锁已中毒");
            if flights
                .get(&target)
                .is_some_and(|f| Arc::ptr_eq(f, &flight))
            {
                flights.remove(&target);
            }
        }
        result
    }

    pub(crate) fn generation(&self, target: Option<Service>) -> Option<Arc<Flight>> {
        self.flights
            .lock()
            .expect("认证锁已中毒")
            .get(&target)
            .cloned()
    }

    pub(crate) fn expire(&self, target: Option<Service>, generation: &Arc<Flight>) {
        let mut flights = self.flights.lock().expect("认证锁已中毒");
        if flights
            .get(&target)
            .is_some_and(|f| Arc::ptr_eq(f, generation))
        {
            flights.remove(&target);
            self.update(target, AuthState::Expired);
        }
    }

    pub(crate) fn auth_state(&self, service: Service) -> AuthState {
        self.state
            .lock()
            .expect("站点状态锁已中毒")
            .sites
            .get(&service)
            .copied()
            .unwrap_or_default()
    }
}

impl Sessions {
    pub(crate) fn new(direct: RouteSession, webvpn: RouteSession) -> Self {
        Self {
            direct: Mutex::new(Arc::new(direct)),
            webvpn: Mutex::new(Arc::new(webvpn)),
        }
    }

    fn slot(&self, mode: AccessMode) -> &Mutex<Arc<RouteSession>> {
        match mode {
            AccessMode::Direct => &self.direct,
            AccessMode::WebVpn => &self.webvpn,
        }
    }

    pub(crate) fn current(&self, mode: AccessMode) -> Arc<RouteSession> {
        self.slot(mode).lock().expect("会话锁已中毒").clone()
    }

    pub(crate) fn gateway_state(&self) -> AuthState {
        self.current(AccessMode::WebVpn).status(None)
    }

    pub(crate) fn replace(&self, mode: AccessMode, session: RouteSession) {
        let next = Arc::new(session);
        // 锁只保护当前引用。在途请求可继续使用旧代，旧客户端也在锁外释放。
        let _old = {
            let mut current = self.slot(mode).lock().expect("会话锁已中毒");
            std::mem::replace(&mut *current, next)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retired_state_cannot_override_new_gateway_or_site() {
        let sessions = Sessions::new(
            RouteSession::new(AccessMode::Direct, Client::new()),
            RouteSession::new(AccessMode::WebVpn, Client::new()),
        );
        let old = sessions.current(AccessMode::WebVpn);
        sessions.replace(
            AccessMode::WebVpn,
            RouteSession::new(AccessMode::WebVpn, Client::new()),
        );
        {
            let mut state = old.state.lock().unwrap();
            state.sites.insert(Service::Lms, AuthState::Authenticated);
            let ChannelState::WebVpn { gateway } = &mut state.channel else {
                panic!()
            };
            *gateway = AuthState::Authenticated;
        }
        assert_eq!(sessions.gateway_state(), AuthState::Uninitialized);
        assert_eq!(
            sessions
                .current(AccessMode::WebVpn)
                .auth_state(Service::Lms),
            AuthState::Uninitialized
        );
    }
}

#[cfg(test)]
mod concurrency {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    #[tokio::test]
    async fn overlapping_failures_are_shared_and_delayed_expiry_cannot_erase_a_new_login() {
        let route = RouteSession::new(AccessMode::Direct, Client::new());
        let target = Some(Service::Lms);
        let count = AtomicUsize::new(0);
        let ready = Notify::new();
        let work = || {
            route.ensure(target, async {
                count.fetch_add(1, Ordering::SeqCst);
                ready.notified().await;
                Err(crate::Error::MfaRequired)
            })
        };
        let (a, b, _) = tokio::join!(biased;work(),work(),async{ready.notify_one()});
        assert!(matches!(
            (a, b),
            (
                Err(crate::Error::MfaRequired),
                Err(crate::Error::MfaRequired)
            )
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);

        route.ensure(target, async { Ok(()) }).await.unwrap();
        let old = route.generation(target).unwrap();
        route.expire(target, &old);
        route.ensure(target, async { Ok(()) }).await.unwrap();
        route.expire(target, &old);
        assert_eq!(route.status(target), AuthState::Authenticated);
    }

    #[tokio::test]
    async fn cancelling_initializer_does_not_strand_waiters() {
        let route = Arc::new(RouteSession::new(AccessMode::WebVpn, Client::new()));
        let started = Arc::new(Notify::new());
        let task = tokio::spawn({
            let route = route.clone();
            let started = started.clone();
            async move {
                route
                    .ensure(None, async {
                        started.notify_one();
                        std::future::pending().await
                    })
                    .await
            }
        });
        started.notified().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            route.ensure(None, async { Ok(()) }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(route.status(None), AuthState::Authenticated);
    }
}
