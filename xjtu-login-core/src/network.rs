//! 在校园业务请求发出前选定通道。匿名探测使用单独的短期客户端，不读写账号的 Cookie。
use crate::{AccessMode, Error, Result, SsoSite, endpoints::CAS, http::origin_is};
use reqwest::{
    Client, StatusCode,
    header::{HeaderValue, LOCATION},
    redirect::Policy,
};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

const TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub(crate) struct Network(Mutex<Option<(Instant, AccessMode)>>);

impl Network {
    pub(crate) async fn invalidate(&self) {
        *self.0.lock().await = None;
    }

    pub(crate) async fn resolve(
        &self,
        detect: impl Future<Output = Result<AccessMode>>,
    ) -> Result<AccessMode> {
        // 只串行化一组短探测，业务请求及认证不持有此锁。
        let mut latest = self.0.lock().await;
        if let Some((at, mode)) = *latest
            && at.elapsed() < TTL
        {
            return Ok(mode);
        }
        let mode = detect.await?;
        *latest = Some((Instant::now(), mode));
        Ok(mode)
    }
}

fn matches_cas(site: SsoSite, status: StatusCode, location: Option<&str>) -> bool {
    if status != StatusCode::FOUND {
        return false;
    }
    let Some(url) = location.and_then(|s| Url::parse(s).ok()) else {
        return false;
    };
    if !origin_is(&url, CAS) || url.path() != "/cas/login" {
        return false;
    }
    let mut services = url.query_pairs().filter(|(key, _)| key == "service");
    let Some((_, value)) = services.next() else {
        return false;
    };
    services.next().is_none()
        && Url::parse(&value).is_ok_and(|u| site.accepts(&u) && u.path() == "/cas/callback")
}

async fn probe(client: &Client, site: SsoSite) -> bool {
    let Ok(response) = client.get(site.entry_url()).send().await else {
        return false;
    };
    matches_cas(
        site,
        response.status(),
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
    )
}

async fn vote(first: impl Future<Output = bool>, second: impl Future<Output = bool>) -> AccessMode {
    let (a, b) = tokio::join!(first, second);
    if a && b {
        AccessMode::Direct
    } else {
        AccessMode::WebVpn
    }
}

pub(crate) async fn detect(
    ua: &HeaderValue,
    timeout: Option<Duration>,
    connect: Option<Duration>,
) -> Result<AccessMode> {
    let bounded = |v: Option<Duration>| v.unwrap_or(PROBE_TIMEOUT).min(PROBE_TIMEOUT);
    let client = Client::builder()
        .no_proxy()
        // 两个考勤入口的 HTTP/1.1 CSP 使用折行。仅匿名探测客户端兼容折行。
        .http1_allow_obsolete_multiline_headers_in_responses(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(ua.clone())
        .timeout(bounded(timeout))
        .connect_timeout(bounded(connect))
        .build()
        .map_err(|_| Error::Unexpected("创建匿名网络探测客户端失败"))?;
    Ok(vote(
        probe(&client, SsoSite::Undergraduate),
        probe(&client, SsoSite::Postgraduate),
    )
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;
    #[test]
    fn require_exact_cas_target_and_matching_callback() {
        let expected = "https://login.xjtu.edu.cn/cas/login?service=https%3A%2F%2Fbk-kq.xjtu.edu.cn%2Fcas%2Fcallback";
        let check = |addr: &str| matches_cas(SsoSite::Undergraduate, StatusCode::FOUND, Some(addr));
        assert!(check(expected));
        assert!(!check(&expected.replace("bk-kq", "yjs-kq")));
        assert!(!check(
            &expected.replace("login.xjtu.edu.cn", "login.xjtu.edu.cn.example.org")
        ));
        assert!(!check(&expected.replace("callback", "other")));
        assert!(!matches_cas(
            SsoSite::Undergraduate,
            StatusCode::OK,
            Some(expected)
        ));
    }
    #[tokio::test]
    async fn direct_requires_both_probes() {
        for (a, b) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                vote(ready(a), ready(b)).await,
                if a && b {
                    AccessMode::Direct
                } else {
                    AccessMode::WebVpn
                }
            );
        }
    }
    #[tokio::test]
    async fn concurrent_requests_share_one_batch_until_network_changes() {
        let cache = Network::default();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let detect = || async {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(AccessMode::Direct)
        };
        let (first, second) = tokio::join!(cache.resolve(detect()), cache.resolve(detect()));
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(count.into_inner(), 1);
        cache.invalidate().await;
        assert_eq!(
            cache.resolve(ready(Ok(AccessMode::WebVpn))).await.unwrap(),
            AccessMode::WebVpn
        );
        *cache.0.lock().await = Some((Instant::now() - TTL, AccessMode::WebVpn));
        assert_eq!(
            cache.resolve(ready(Ok(AccessMode::Direct))).await.unwrap(),
            AccessMode::Direct
        );
    }
}
