use super::*;
use crate::{AccessPolicy, Requester};
const YWTB: &str = "https://login.xjtu.edu.cn/cas/login?service=https%3A%2F%2Fywtb.xjtu.edu.cn%2F%3Fpath%3Dhttps%253A%252F%252Fywtb.xjtu.edu.cn%252Fmain.html%2523%252FIndex";
const HELLO_LOGIN: &str = "https://org.xjtu.edu.cn/openplatform/oauth/authorize?appId=966&redirectUri=https%3A%2F%2Fhello.xjtu.edu.cn%2Fyingxin%2Flogin%2Fxjtu%2Foauth%2Fpc&responseType=code&scope=user_info&state=pc";
const CARD_LOGIN: &str =
    "https://ncard.xjtu.edu.cn/berserker-base/redirect?type=login&loginFrom=h5&synAccessSource=h5";
const EGC_LOGIN: &str = "https://login.xjtu.edu.cn/cas/oauth2.0/authorize?response_type=code&client_id=1596&redirect_uri=https%3A%2F%2Forg.xjtu.edu.cn%2Fopenplatform%2Foauth%2Fauthorizesw%3Fredirect_uri%3Dbase64aHR0cHM6Ly9lZ2MueGp0dS5lZHUuY24vcGFnZS9jYXMvcmVjZWl2ZUNhcy5odG1sP3ZlcnNpb249U0FGVF9WRVJTSU9O&state=1995";

/// 带独立 CAS 或 OAuth 回调的站点。只允许预定义入口。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SsoSite {
    Hello,
    Portal,
    Card,
    Coupons,
    Undergraduate,
    Postgraduate,
    Sports,
    JwApp,
}

impl SsoSite {
    pub(crate) fn entry_url(self) -> Url {
        Url::parse(self.entry()).expect("预定义站点地址应有效")
    }
    fn entry(self) -> &'static str {
        match self {
            Self::Sports => {
                "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/login/xjtuLogin"
            }
            Self::JwApp => {
                "https://org.xjtu.edu.cn/openplatform/oauth/authorize?appId=1370&redirectUri=http%3A%2F%2Fjwapp.xjtu.edu.cn%2Fapp%2Findex&responseType=code&scope=user_info&state=1234"
            }
            Self::Hello => HELLO_LOGIN,
            Self::Portal => YWTB,
            Self::Card => CARD_LOGIN,
            Self::Coupons => EGC_LOGIN,
            Self::Undergraduate => "https://bk-kq.xjtu.edu.cn/sa/auth/cas/login/student-pc",
            Self::Postgraduate => "https://yjs-kq.xjtu.edu.cn/sa/auth/cas/login/student-pc",
        }
    }
    pub(crate) fn accepts(self, url: &Url) -> bool {
        if self == Self::Hello {
            return origin_is(url, "http://hello.xjtu.edu.cn")
                || origin_is(url, "https://hello.xjtu.edu.cn");
        }
        origin_is(
            url,
            match self {
                Self::JwApp => "https://jwapp.xjtu.edu.cn",
                Self::Sports => "https://tyxylp.xjtu.edu.cn",
                Self::Hello => "http://hello.xjtu.edu.cn",
                Self::Portal => "https://ywtb.xjtu.edu.cn",
                Self::Card => "https://ncard.xjtu.edu.cn",
                Self::Coupons => "https://egc.xjtu.edu.cn",
                Self::Undergraduate => "https://bk-kq.xjtu.edu.cn",
                Self::Postgraduate => "https://yjs-kq.xjtu.edu.cn",
            },
        )
    }
    pub(super) fn complete(self, url: &Url) -> bool {
        if self == Self::JwApp {
            let fragment_query = url
                .fragment()
                .and_then(|s| s.split_once('?'))
                .map_or("", |(_, query)| query);
            return self.accepts(url)
                && url
                    .query_pairs()
                    .chain(url::form_urlencoded::parse(fragment_query.as_bytes()))
                    .any(|(k, v)| k == "token" && !v.is_empty());
        }
        if self == Self::Sports {
            return self.accepts(url)
                && url.path() == "/bdlp_h5_fitness_test/view/h5xajt/"
                && url
                    .fragment()
                    .is_some_and(|s| s.starts_with("/pages/index/index?"));
        }
        let key = match self {
            Self::Hello => "token",
            Self::Coupons => "code",
            _ => "ticket",
        };
        self.accepts(url) && url.query_pairs().any(|(k, v)| k == key && !v.is_empty())
    }
}

/// 一次性站点回调和同通道的后续请求器。回调含短期票据，禁止写入日志。
pub struct SsoGrant {
    pub callback: Url,
    pub requester: Requester,
    pub mode: AccessMode,
}

impl AccountContext {
    pub async fn site_login(&self, policy: AccessPolicy, site: SsoSite) -> Result<SsoGrant> {
        let entry = site.entry_url();
        let mut choice = policy.start(self, &entry).await;
        let first = self.site_attempt(site, &mut choice, entry.clone()).await;
        if first.is_err() && choice.fallback() {
            return self.site_attempt(site, &mut choice, entry).await;
        }
        first
    }
    pub(crate) async fn site_attempt(
        &self,
        site: SsoSite,
        choice: &mut crate::routing::Choice,
        entry: Url,
    ) -> Result<SsoGrant> {
        let mode = choice.mode;
        let route = self.route(mode);
        prepare(self, &route, mode, None).await?;
        let _guard = route.cas.lock().await;
        if !std::sync::Arc::ptr_eq(&route, &self.route(mode)) {
            return Err(Error::SessionExpired);
        }
        let callback = match cas::follow(
            choice.client(&route),
            &route.client,
            self,
            choice,
            entry,
            Some(site),
            |_| Ok(()),
        )
        .await?
        {
            cas::Landing::Grant(url) => url,
            cas::Landing::Page(_) => return Err(Error::SessionExpired),
        };
        Ok(SsoGrant {
            callback,
            requester: self.requester().bind(mode, &route),
            mode,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessMode::Direct, Account};
    use axum::{Router, response::Redirect, routing::get};
    #[test]
    fn only_expected_callback_origin_and_field_complete_a_grant() {
        for bad in [
            "https://ncard.xjtu.edu.cn.evil.test/?ticket=example",
            "https://ncard.xjtu.edu.cn:8080/?ticket=example",
            "http://ncard.xjtu.edu.cn/?ticket=example",
            "https://foo@ncard.xjtu.edu.cn/?ticket=example",
            "https://other.xjtu.edu.cn/?ticket=example",
            "https://ncard.xjtu.edu.cn/?code=example",
        ] {
            assert!(!SsoSite::Card.complete(&Url::parse(bad).unwrap()));
        }
    }
    #[tokio::test]
    async fn card_flow_never_requires_lms_and_cannot_cross_clear() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/",
            get(|| async { Redirect::temporary("https://ncard.xjtu.edu.cn/?ticket=example") }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = AccountContext::builder(Account::new("student", "example".into()).unwrap())
            .visitor_id("example")
            .build()
            .unwrap();
        ctx.forget_password();
        let grant = ctx
            .site_attempt(
                SsoSite::Card,
                &mut crate::routing::Choice::fixed(Direct),
                Url::parse(&base).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            ctx.auth_state(Direct, Service::Lms),
            AuthState::Uninitialized
        );
        let pending = grant.requester.get(&base);
        ctx.clear_session(Direct).unwrap();
        assert!(matches!(pending.send().await, Err(Error::SessionExpired)));
        server.abort();
    }
}
