//! 会话代内复用换票结果。缓存中只持有短期业务令牌，不持有账号、请求器或一次性票据。
use super::*;
use crate::{AccessMode, RequestBuilder, SsoSite, routing::Choice};
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

type Flight = Arc<OnceCell<Result<String>>>;
#[derive(Default)]
struct Tokens(Mutex<Vec<(SsoSite, Flight)>>);

impl Tokens {
    async fn acquire(
        &self,
        site: SsoSite,
        exchange: impl Future<Output = Result<String>>,
    ) -> Result<Flight> {
        let flight = {
            let mut slots = self.0.lock().expect("站点令牌锁已中毒");
            if let Some((_, flight)) = slots.iter().find(|(key, _)| *key == site) {
                flight.clone()
            } else {
                let flight = Arc::new(OnceCell::new());
                slots.push((site, flight.clone()));
                flight
            }
        };
        if let Err(e) = flight.get_or_init(|| exchange).await {
            self.invalidate(&flight);
            return Err(e.clone());
        }
        Ok(flight)
    }
    fn invalidate(&self, flight: &Flight) {
        self.0
            .lock()
            .expect("站点令牌锁已中毒")
            .retain(|(_, f)| !Arc::ptr_eq(f, flight));
    }
}

pub(crate) struct SiteToken {
    services: Services,
    mode: AccessMode,
    site: SsoSite,
    cache: Arc<Tokens>,
    client: Requester,
}
impl Services {
    pub(crate) async fn site_token(&self, site: SsoSite) -> Result<SiteToken> {
        let mut choice = self.policy.start(&self.ctx, &site.entry_url()).await;
        let first = self.token_on(site, &mut choice).await;
        if first.is_err() && choice.fallback() {
            return self.token_on(site, &mut choice).await;
        }
        first
    }
    async fn token_on(&self, site: SsoSite, choice: &mut Choice) -> Result<SiteToken> {
        let mode = choice.mode;
        let (cache, client) = self.ctx.route_extension::<Tokens>(mode);
        let token = SiteToken {
            services: self.clone(),
            mode,
            site,
            cache,
            client,
        };
        token.flight_on(choice).await?;
        Ok(token)
    }
}

fn expired(result: &crate::Result<Value>) -> bool {
    match result {
        Err(crate::Error::Http(_, status)) => status.as_u16() == 401,
        Ok(v) => v["code"] == 401 || v["code"] == "401" || v["error"] == "invalid_token",
        _ => false,
    }
}
impl SiteToken {
    fn check_generation(&self) -> Result<()> {
        if !Arc::ptr_eq(
            &self.cache,
            &self.services.ctx.route_extension::<Tokens>(self.mode).0,
        ) {
            return Err(crate::Error::SessionExpired.into());
        }
        Ok(())
    }
    async fn flight_on(&self, choice: &mut Choice) -> Result<Flight> {
        self.check_generation()?;
        self.cache
            .acquire(self.site, async {
                let grant = self
                    .services
                    .ctx
                    .site_attempt(self.site, choice, self.site.entry_url())
                    .await?;
                self.check_generation()?;
                self.services.exchange(self.site, grant).await
            })
            .await
    }

    /// 仅用于无副作用的业务查询。原认证交换和回调票据不会重放。
    pub(crate) async fn read(
        &self,
        build: impl Fn(&Requester, &str) -> RequestBuilder,
    ) -> Result<Value> {
        self.check_generation()?;
        // 命中令牌缓存时没有登录入口请求，首个读取才会发现换网。
        let mut choice = self
            .services
            .policy
            .start(&self.services.ctx, &self.site.entry_url())
            .await;
        let result = self.read_on(&mut choice, &build).await;
        if result.is_err() && choice.fallback() {
            return self.read_on(&mut choice, &build).await;
        }
        result
    }

    async fn read_on(
        &self,
        choice: &mut Choice,
        build: &impl Fn(&Requester, &str) -> RequestBuilder,
    ) -> Result<Value> {
        let other;
        let token = if self.mode == choice.mode {
            self
        } else {
            other = self.services.token_on(self.site, choice).await?;
            &other
        };
        for _ in 0..2 {
            let flight = token.flight_on(choice).await?;
            let value = flight
                .get()
                .expect("令牌未初始化")
                .as_ref()
                .map_err(Clone::clone)?;
            let request = build(&token.client, value);
            let result = if request.read_only() {
                let response = request.send_on(choice).await?;
                crate::request::json_body(response).await
            } else {
                request.send_json().await
            };
            if !expired(&result) {
                return result.map_err(Into::into);
            }
            token.cache.invalidate(&flight);
        }
        Err(Error::Authorization("站点令牌"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Account;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_exchange_once_and_late_expiration_is_harmless() {
        let cache = Tokens::default();
        let calls = AtomicUsize::new(0);
        let get = || {
            cache.acquire(SsoSite::Card, async {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok("synthetic".into())
            })
        };
        let (first, second) = tokio::join!(get(), get());
        let first = first.unwrap();
        assert!(Arc::ptr_eq(&first, &second.unwrap()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        cache.invalidate(&first);
        let fresh = get().await.unwrap();
        cache.invalidate(&first);
        assert!(Arc::ptr_eq(&fresh, &get().await.unwrap()));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let other = cache
            .acquire(SsoSite::Portal, async { Ok("portal".into()) })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&fresh, &other));
    }

    #[tokio::test]
    async fn failed_or_cancelled_exchange_does_not_stick() {
        let cache = Tokens::default();
        let calls = AtomicUsize::new(0);
        let fail = || {
            cache.acquire(SsoSite::Portal, async {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Err(Error::Request(crate::Error::MfaRequired))
            })
        };
        let (a, b) = tokio::join!(fail(), fail());
        assert!(a.is_err() && b.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::select! {
            biased;
            _=cache.acquire(SsoSite::Portal,std::future::pending())=>panic!("unexpected completion"),
            _=tokio::task::yield_now()=>()
        }
        assert!(
            cache
                .acquire(SsoSite::Portal, async { Ok("new".into()) })
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn cache_follows_context_route_and_generation() {
        let user = || {
            AccountContext::builder(Account::new("synthetic", "example".into()).unwrap())
                .visitor_id("test")
                .build()
                .unwrap()
        };
        let a = user();
        let b = user();
        let cache = |ctx: &AccountContext, mode| ctx.route_extension::<Tokens>(mode).0;
        let direct = cache(&a, AccessMode::Direct);
        let vpn = cache(&a, AccessMode::WebVpn);
        assert!(!Arc::ptr_eq(&direct, &vpn));
        assert!(!Arc::ptr_eq(&direct, &cache(&b, AccessMode::Direct)));
        direct
            .acquire(SsoSite::Card, async { Ok("stub".into()) })
            .await
            .unwrap();
        let old = a
            .clone()
            .services()
            .site_token(SsoSite::Card)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&direct, &old.cache));
        a.clear_session(AccessMode::Direct).unwrap();
        assert!(matches!(
            old.flight_on(&mut Choice::fixed(AccessMode::Direct)).await,
            Err(Error::Request(crate::Error::SessionExpired))
        ));
        assert!(Arc::ptr_eq(&vpn, &cache(&a, AccessMode::WebVpn)));
    }

    #[tokio::test]
    async fn cached_attendance_read_rebuilds_request_for_new_route() {
        use crate::routing::tests::{Fixture, MOCK};
        let ctx = AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap();
        let site = SsoSite::Undergraduate;
        for (mode, label) in [(AccessMode::Direct, "direct"), (AccessMode::WebVpn, "vpn")] {
            ctx.route_extension::<Tokens>(mode)
                .0
                .acquire(site, async { Ok(label.to_owned()) })
                .await
                .unwrap();
        }
        let token = ctx.services().site_token(site).await.unwrap();
        let fixture = Fixture::new(true).await;
        let labels = Mutex::new(Vec::new());
        let read = || {
            token.read(|client, label| {
                labels.lock().unwrap().push(label.to_owned());
                client.get("https://bk-kq.xjtu.edu.cn/sa/test")
            })
        };
        for _ in 0..2 {
            let v = MOCK.scope(fixture.clone(), read()).await.unwrap();
            assert_eq!(v["ok"], true);
        }
        assert_eq!(labels.into_inner().unwrap(), ["direct", "vpn", "vpn"]);
        assert_eq!(fixture.counts(), [1, 2, 2]);
    }

    #[test]
    fn authorization_denial_does_not_trigger_new_login() {
        assert!(expired(&Ok(json!({"code":401}))));
        assert!(expired(&Ok(json!({"error":"invalid_token"}))));
        assert!(!expired(&Ok(json!({"code":403}))));
        assert!(!expired(&Err(crate::Error::Transport)));
    }
}
