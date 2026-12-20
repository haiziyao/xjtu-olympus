//! 会话代内复用换票结果。缓存中只持有短期业务令牌，不持有账号、请求器或一次性票据。
use super::*;
use crate::{AccessMode, AccessPolicy, RequestBuilder, SsoSite};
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
        let mode = site.mode(&self.ctx, self.policy).await?;
        let (cache, client) = self.ctx.route_extension::<Tokens>(mode);
        let token = SiteToken {
            services: self.clone(),
            mode,
            site,
            cache,
            client,
        };
        token.flight().await?;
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
    async fn flight(&self) -> Result<Flight> {
        self.check_generation()?;
        self.cache
            .acquire(self.site, async {
                let policy = match self.mode {
                    AccessMode::Direct => AccessPolicy::Direct,
                    AccessMode::WebVpn => AccessPolicy::WebVpn,
                };
                let grant = self.services.ctx.site_login(policy, self.site).await?;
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
        for _ in 0..2 {
            let flight = self.flight().await?;
            let value = flight
                .get()
                .expect("令牌未初始化")
                .as_ref()
                .map_err(Clone::clone)?;
            let result = build(&self.client, value).send_json().await;
            if !expired(&result) {
                return result.map_err(Into::into);
            }
            self.cache.invalidate(&flight);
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
            old.flight().await,
            Err(Error::Request(crate::Error::SessionExpired))
        ));
        assert!(Arc::ptr_eq(&vpn, &cache(&a, AccessMode::WebVpn)));
    }

    #[test]
    fn authorization_denial_does_not_trigger_new_login() {
        assert!(expired(&Ok(json!({"code":401}))));
        assert!(expired(&Ok(json!({"error":"invalid_token"}))));
        assert!(!expired(&Ok(json!({"code":403}))));
        assert!(!expired(&Err(crate::Error::Transport)));
    }
}
