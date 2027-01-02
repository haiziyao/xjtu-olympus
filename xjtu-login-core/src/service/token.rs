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
    /// Drop short-lived site tokens after an external H5 SSO handoff. The
    /// platform allows only one active session; the next native read must
    /// establish a fresh one instead of reusing the invalidated token.
    pub fn invalidate_site_token(&self, site: SsoSite) {
        for mode in [AccessMode::Direct, AccessMode::WebVpn] {
            let (cache, _) = self.ctx.route_extension::<Tokens>(mode);
            cache
                .0
                .lock()
                .expect("站点令牌锁已中毒")
                .retain(|(key, _)| *key != site);
        }
    }

    pub(crate) async fn site_token(&self, site: SsoSite) -> Result<SiteToken> {
        if site == SsoSite::Hello {
            if self.policy == crate::AccessPolicy::Direct {
                return Err(Error::UnsupportedRoute);
            }
            return self
                .token_on(site, &mut Choice::fixed(AccessMode::WebVpn))
                .await;
        }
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

fn expired(site: SsoSite, result: &crate::Result<Value>) -> bool {
    match result {
        Err(crate::Error::Http(_, status)) => status.as_u16() == 401,
        Ok(v)
            if matches!(site, SsoSite::Undergraduate | SsoSite::Postgraduate)
                && (v["code"] == 4001 || v["code"] == "4001") =>
        {
            true
        }
        Ok(v) if site == SsoSite::Sports && super::sports::expired(v) => true,
        Ok(v) => v["code"] == 401 || v["code"] == "401" || v["error"] == "invalid_token",
        _ => false,
    }
}
impl From<SsoSite> for registry::Auth {
    fn from(site: SsoSite) -> Self {
        match site {
            SsoSite::Portal => Self::Portal,
            SsoSite::Hello => Self::Hello,
            SsoSite::Card => Self::Card,
            SsoSite::Coupons => Self::Coupons,
            SsoSite::Undergraduate => Self::Undergraduate,
            SsoSite::Postgraduate => Self::Postgraduate,
            SsoSite::JwApp => Self::JwApp,
            SsoSite::Sports => Self::Sports,
        }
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

    /// 一次性变更。仅接受已登记的业务目标。发出后不再重新换票或换通道。
    pub(super) async fn write_once(
        &self,
        id: u8,
        build: impl FnOnce(&Requester, &str) -> RequestBuilder,
    ) -> Result<Value> {
        self.check_generation()?;
        let op = registry::operation(id);
        if op.effect != registry::Effect::Write
            || op.auth != self.site.into()
            || op.route == registry::Route::Blocked
        {
            return Err(Error::Unsupported("未授权的写入目标"));
        }
        let flight = self.flight_on(&mut Choice::fixed(self.mode)).await?;
        let value = flight
            .get()
            .ok_or(Error::Authorization("站点令牌"))?
            .as_ref()
            .map_err(Clone::clone)?;
        let request = build(&self.client, value);
        let (method, url) = request.logical_target()?;
        if !op.permits(self.site.into(), method, url) {
            return Err(Error::Unsupported("写入地址或方法不匹配"));
        }
        self.check_generation()?;
        let response = request
            .send_once()
            .await
            .map_err(|_| Error::OutcomeUnknown("业务操作"))?;
        let result = crate::request::json_body(response).await;
        if expired(self.site, &result) {
            self.cache.invalidate(&flight);
        }
        result.map_err(|_| Error::OutcomeUnknown("业务操作"))
    }

    /// 仅用于无副作用的业务查询。原认证交换和回调票据不会重放。
    pub(crate) async fn read(
        &self,
        build: impl Fn(&Requester, &str) -> RequestBuilder,
    ) -> Result<Value> {
        self.check_generation()?;
        if self.site == SsoSite::Hello {
            if self.services.policy == crate::AccessPolicy::Direct {
                return Err(Error::UnsupportedRoute);
            }
            return self
                .read_on(&mut Choice::fixed(AccessMode::WebVpn), &build)
                .await;
        }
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
            // 验证最终业务请求，不能只凭换票入口或共享域名决定令牌可发送的目标。
            let (method, url) = request.logical_target()?;
            let op = registry::checked_read(token.site.into(), method, url)?;
            let result = if request.read_only() {
                let response = request.send_on(choice).await?;
                crate::request::json_body(response).await
            } else {
                request.send_json().await
            };
            if !expired(token.site, &result) {
                return result.map_err(Into::into);
            }
            token.cache.invalidate(&flight);
            if !op.allows_refresh() {
                break;
            }
        }
        Err(Error::Authorization("站点令牌"))
    }

    pub(crate) async fn read_text(
        &self,
        build: impl Fn(&Requester, &str) -> RequestBuilder,
    ) -> Result<String> {
        self.check_generation()?;
        let mut choice = self
            .services
            .policy
            .start(&self.services.ctx, &self.site.entry_url())
            .await;
        for _ in 0..2 {
            let flight = self.flight_on(&mut choice).await?;
            let value = flight
                .get()
                .expect("令牌未初始化")
                .as_ref()
                .map_err(Clone::clone)?;
            let request = build(&self.client, value);
            let (method, url) = request.logical_target()?;
            let op = registry::checked_read(self.site.into(), method, url)?;
            let response = request.send_on(&mut choice).await?;
            if response.status().as_u16() == 401 {
                self.cache.invalidate(&flight);
                if !op.allows_refresh() {
                    break;
                }
                continue;
            }
            if !response.status().is_success() {
                return Err(crate::Error::Http("查询响应", response.status()).into());
            }
            let text = response
                .text()
                .await
                .map_err(|_| crate::Error::Transport)?;
            return Ok(text);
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
    async fn token_cannot_be_sent_to_other_profiles_or_writes() {
        use crate::routing::tests::{Fixture, MOCK};
        let ctx = AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("local-test")
            .build()
            .unwrap();
        let site = SsoSite::Undergraduate;
        ctx.route_extension::<Tokens>(AccessMode::Direct)
            .0
            .acquire(site, async { Ok("synthetic".into()) })
            .await
            .unwrap();
        let token = ctx
            .services()
            .policy(crate::AccessPolicy::Direct)
            .site_token(site)
            .await
            .unwrap();
        let fixture = Fixture::new(false).await;
        for id in [1, 31, 34, 54] {
            let op = registry::operation(id);
            let attempt = token.read(|client, value| {
                client
                    .request(op.method.clone(), op.url)
                    .header("X-Business-Token", value)
            });
            assert!(matches!(
                MOCK.scope(fixture.clone(), attempt).await,
                Err(Error::Unsupported(_))
            ));
        }
        assert_eq!(fixture.counts(), [0, 0, 0]);
    }

    #[tokio::test]
    async fn only_registered_mutations_can_be_sent_and_never_replayed() {
        use crate::routing::tests::{Fixture, MOCK};
        let ctx = AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("loopback")
            .build()
            .unwrap();
        for (site, id) in [
            (SsoSite::Portal, 12),
            (SsoSite::Undergraduate, 31),
            (SsoSite::Sports, 89),
        ] {
            ctx.route_extension::<Tokens>(AccessMode::Direct)
                .0
                .acquire(site, async { Ok("stub".into()) })
                .await
                .unwrap();
            let token = ctx
                .services()
                .policy(crate::AccessPolicy::Direct)
                .site_token(site)
                .await
                .unwrap();
            let fixture = Fixture::new(false).await;
            let bad = token.write_once(id, |c, _| c.get(registry::url(54)));
            assert!(matches!(
                MOCK.scope(fixture.clone(), bad).await,
                Err(Error::Unsupported(_))
            ));
            let denied = token.write_once(90, |_, _| panic!("staff path cannot be built"));
            assert!(matches!(denied.await, Err(Error::Unsupported(_))));
            assert_eq!(fixture.counts(), [0, 0, 0]);
            let send = || {
                token.write_once(id, |c, _| {
                    c.request(registry::operation(id).method.clone(), registry::url(id))
                })
            };
            MOCK.scope(fixture.clone(), send()).await.unwrap();
            assert_eq!(fixture.counts(), [1, 0, 1]);
            let unreachable = Fixture::new(true).await;
            assert!(matches!(
                MOCK.scope(unreachable.clone(), send()).await,
                Err(Error::OutcomeUnknown(_))
            ));
            assert_eq!(unreachable.counts(), [1, 0, 0]);
        }
    }

    #[test]
    fn attendance_expiry_codes_are_scoped() {
        for code in [json!(4001), json!("4001")] {
            let value = Ok(json!({"code":code}));
            assert!(expired(SsoSite::Undergraduate, &value));
            assert!(expired(SsoSite::Postgraduate, &value));
            assert!(!expired(SsoSite::Portal, &value));
        }
    }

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
    async fn invalidate_site_token_drops_only_requested_site_on_both_routes() {
        let ctx = AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap();
        for mode in [AccessMode::Direct, AccessMode::WebVpn] {
            for site in [SsoSite::Card, SsoSite::Sports] {
                ctx.route_extension::<Tokens>(mode)
                    .0
                    .acquire(site, async { Ok("synthetic".into()) })
                    .await
                    .unwrap();
            }
        }
        ctx.services().invalidate_site_token(SsoSite::Sports);
        for mode in [AccessMode::Direct, AccessMode::WebVpn] {
            let cache = ctx.route_extension::<Tokens>(mode).0;
            let cached: Vec<_> = cache
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(site, _)| *site)
                .collect();
            assert_eq!(cached.len(), 1);
            assert!(cached[0] == SsoSite::Card);
        }
        ctx.services().invalidate_site_token(SsoSite::Card);
        for mode in [AccessMode::Direct, AccessMode::WebVpn] {
            assert!(
                ctx.route_extension::<Tokens>(mode)
                    .0
                    .0
                    .lock()
                    .unwrap()
                    .is_empty()
            );
        }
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
                client.get(registry::url(24))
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
        assert!(expired(SsoSite::Card, &Ok(json!({"code":401}))));
        assert!(expired(
            SsoSite::Card,
            &Ok(json!({"error":"invalid_token"}))
        ));
        assert!(!expired(SsoSite::Card, &Ok(json!({"code":403}))));
        assert!(!expired(SsoSite::Card, &Err(crate::Error::Transport)));
    }
}
