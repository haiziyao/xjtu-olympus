use super::*;
use crate::{
    SsoSite,
    endpoints::{CAS, WEBVPN},
    http::{location, origin_is},
    webvpn::address,
};
use reqwest::Client;
use tokio::time::{Instant as Clock, sleep_until, timeout};

const HEAD_START: Duration = Duration::from_millis(400);
const PREFER_DIRECT: Duration = Duration::from_millis(750);

/// 允许匿名预热的固定入口，不接受业务参数、账号或任意 URL。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteTarget {
    Undergraduate,
    Postgraduate,
    Library,
    Evaluation,
}

impl RouteTarget {
    pub(crate) fn identify(url: &Url) -> Option<Self> {
        match url.origin().ascii_serialization().as_str() {
            "https://bk-kq.xjtu.edu.cn" => Some(Self::Undergraduate),
            "https://yjs-kq.xjtu.edu.cn" => Some(Self::Postgraduate),
            "http://rg.lib.xjtu.edu.cn:8086" => Some(Self::Library),
            "http://gste.xjtu.edu.cn" => Some(Self::Evaluation),
            _ => None,
        }
    }

    fn entry(self) -> Url {
        match self {
            Self::Undergraduate => SsoSite::Undergraduate.entry_url(),
            Self::Postgraduate => SsoSite::Postgraduate.entry_url(),
            Self::Library => Url::parse("http://rg.lib.xjtu.edu.cn:8086/seat/").unwrap(),
            Self::Evaluation => Url::parse("http://gste.xjtu.edu.cn/login.do").unwrap(),
        }
    }

    // 部分预约与取消接口同样使用 GET，不能仅凭 HTTP 方法认定安全。
    pub(crate) fn safe_entry(url: &Url) -> bool {
        Self::identify(url).is_some_and(|target| target.entry() == *url)
    }

    fn accepts(self, mode: AccessMode, response: &Response) -> bool {
        if !response.status().is_redirection() {
            return false;
        }
        let Ok(next) = location(response) else {
            return false;
        };
        if mode == AccessMode::WebVpn {
            return origin_is(&next, WEBVPN) && next.path() == "/login";
        }
        match self {
            Self::Undergraduate | Self::Postgraduate => {
                let mut services = next.query_pairs().filter(|(k, _)| k == "service");
                response.status().as_u16() == 302
                    && origin_is(&next, CAS)
                    && next.path() == "/cas/login"
                    && services.next().is_some_and(|(_, value)| {
                        Url::parse(&value).is_ok_and(|cb| {
                            Self::identify(&cb) == Some(self) && cb.path() == "/cas/callback"
                        })
                    })
                    && services.next().is_none()
            }
            Self::Library => {
                origin_is(&next, "http://rg.lib.xjtu.edu.cn:8086") && next.path() == "/auth/login/"
            }
            Self::Evaluation => {
                origin_is(&next, "https://cas.xjtu.edu.cn") && next.path() == "/login"
            }
        }
    }
}

impl Slot {
    // 不复用账号 Cookie，也不跟随重定向。检查的只是入口可达性，不是登录状态。
    async fn probe(&self, target: RouteTarget, mode: AccessMode) -> reqwest::Result<Response> {
        let client = self
            .anonymous
            .get_or_try_init(|| async {
                Client::builder()
                    .user_agent("HTTP-Client")
                    .http1_allow_obsolete_multiline_headers_in_responses(true)
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .timeout(CONNECT_LIMIT)
                    .build()
            })
            .await?;
        let url = address(mode, &target.entry()).expect("固定入口可映射到两条通道");
        let request = client.get(url);
        #[cfg(test)]
        let request = tests::loopback(mode, request);
        request.send().await
    }

    async fn gateway_ready(&self, target: RouteTarget, earliest: Clock) -> bool {
        // 热缓存换网后可能有多个直连请求同时变慢。只共享匿名检查，不共享业务响应。
        let flight = {
            let mut active = self.backup.lock().unwrap();
            let flight = active.upgrade().unwrap_or_default();
            *active = Arc::downgrade(&flight);
            flight
        };
        let ready = *flight
            .get_or_init(|| async {
                self.probe(target, AccessMode::WebVpn)
                    .await
                    .is_ok_and(|r| target.accepts(AccessMode::WebVpn, &r))
            })
            .await;
        if ready {
            sleep_until(earliest).await;
        }
        ready
    }

    /// None 表示已确认备用入口可达，交还调用层在对应会话中继续。错误响应不能赢得竞速。
    pub(super) async fn race(
        &self,
        target: RouteTarget,
        primary: impl Future<Output = reqwest::Result<Response>>,
    ) -> Option<reqwest::Result<Response>> {
        let start = Clock::now();
        let backup = async {
            sleep_until(start + HEAD_START).await;
            if !self.gateway_ready(target, start + PREFER_DIRECT).await {
                std::future::pending::<()>().await;
            }
        };
        tokio::pin!(primary);
        tokio::select! {
            biased;
            r=&mut primary => Some(r),
            ready=timeout(CONNECT_LIMIT,backup) => {
                if ready.is_ok() {None} else {Some(primary.await)}
            }
        }
    }

    async fn check(&self, target: RouteTarget) -> crate::Result<AccessMode> {
        use AccessMode::*;
        let result = timeout(CONNECT_LIMIT, async {
            match self.race(target, self.probe(target, Direct)).await {
                None => Some(WebVpn),
                Some(Ok(r)) => target.accepts(Direct, &r).then_some(Direct),
                Some(Err(e)) if unavailable(&e) => self
                    .gateway_ready(target, Clock::now())
                    .await
                    .then_some(WebVpn),
                _ => None,
            }
        })
        .await;
        result.ok().flatten().ok_or(crate::Error::ProbeUnavailable)
    }

    pub(super) fn refresh(self: &Arc<Self>, target: RouteTarget) {
        let previous = *self.preference.lock().unwrap();
        let Some((at, AccessMode::WebVpn)) = previous else {
            return;
        };
        if at.elapsed() < TTL {
            return;
        }
        let Ok(lock) = self.cold.clone().try_lock_owned() else {
            return;
        };
        let mut last = self.last_check.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < TTL) {
            return;
        }
        *last = Some(Instant::now());
        let slot = self.clone();
        let task = async move {
            let _guard = lock;
            if let Ok(mode) = slot.check(target).await {
                let mut current = slot.preference.lock().unwrap();
                if *current == previous {
                    *current = Some((Instant::now(), mode));
                }
            }
        };
        #[cfg(test)]
        if let Ok(mock) = tests::MOCK.try_with(Clone::clone) {
            tokio::spawn(tests::MOCK.scope(mock, task));
            return;
        }
        tokio::spawn(task);
    }
}

impl AccountContext {
    /// 对指定入口做匿名选路，返回按输入顺序排列的通道提示；不建立登录会话。
    /// 同一入口只预热一次，已知偏好不额外发送请求。
    pub async fn prewarm(
        &self,
        targets: &[RouteTarget],
    ) -> Vec<(RouteTarget, crate::Result<AccessMode>)> {
        let run = |target| async move {
            if !targets.contains(&target) {
                return None;
            }
            let url = target.entry();
            let slot = self.routes().slot(&url);
            let _lock = slot.cold.lock().await;
            let mode = if let Some(mode) = slot.current() {
                Ok(mode)
            } else {
                let result = slot.check(target).await;
                if let Ok(mode) = result {
                    *slot.preference.lock().unwrap() = Some((Instant::now(), mode));
                }
                result
            };
            Some((target, mode))
        };
        use RouteTarget::*;
        let (a, b, c, d) = tokio::join!(
            run(Undergraduate),
            run(Postgraduate),
            run(Library),
            run(Evaluation)
        );
        let all = [a, b, c, d];
        targets
            .iter()
            .map(|target| {
                all.iter()
                    .flatten()
                    .find(|(key, _)| key == target)
                    .unwrap()
                    .clone()
            })
            .collect()
    }
}
