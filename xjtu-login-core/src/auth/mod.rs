mod cas;
#[cfg(feature = "service")]
pub(crate) use cas::{Landing, follow};
pub(crate) mod challenge;
pub(crate) mod site;
use crate::{
    AccessMode, AccountContext, AuthState, Error, Result, Service,
    endpoints::*,
    http::{body, location, origin_is, send},
    session::RouteSession,
    webvpn::{address, decode},
};
use reqwest::Response;
use serde_json::Value;
use url::Url;

impl Service {
    fn urls(self) -> (&'static str, &'static str) {
        match self {
            Self::Lms => ("https://lms.xjtu.edu.cn/", LMS_PROFILE),
            Self::LmsNew => ("https://lms-new.xjtu.edu.cn/", LMS_NEW_PROFILE),
            Self::Jwxt => (
                "https://jwxt.xjtu.edu.cn/jwapp/sys/homeapp/index.do",
                JWXT_USER,
            ),
        }
    }
}

pub(crate) fn login_redirect(response: &Response) -> bool {
    if !response.status().is_redirection() {
        return false;
    }
    location(response).and_then(|u| decode(&u)).is_ok_and(|u| {
        (origin_is(&u, CAS) && u.path() == "/cas/login")
            || (origin_is(&u, "https://identity1.xjtu.edu.cn") && u.path().ends_with("/cas/login"))
            || (origin_is(&u, "https://org.xjtu.edu.cn")
                && u.path() == "/openplatform/oauth/authorize")
            || ((origin_is(&u, WEBVPN) || Service::for_url(&u).is_some())
                && (u.path() == "/login" || u.path().starts_with("/login/")))
    })
}

pub(crate) fn expired_json(data: &Value) -> bool {
    data["success"] == false
        && (data["url"]
            .as_str()
            .is_some_and(|v| v.starts_with("/login"))
            || data["message"]
                .as_str()
                .is_some_and(|v| v.contains("会话已经过期") || v.contains("重新登录")))
}

/// 仅限确认的本人接口。门户和网关登录名可能是别名，不作学号绑定。
pub(crate) fn identity_endpoint(url: &Url) -> Option<Service> {
    let site = Service::for_url(url)?;
    let endpoint = site.urls().1;
    (url[..url::Position::AfterPath] == *endpoint).then_some(site)
}

pub(crate) fn validate_identity(
    ctx: &AccountContext,
    target: Option<Service>,
    data: &Value,
) -> Result<()> {
    let number = match target {
        None => {
            let username = data.get("data").unwrap_or(data)["username"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or(Error::IdentityMissing)?;
            // 仅当网关和登录名都是纯数字时直接核对；别名不能用作跨站学号。
            if username.bytes().all(|b| b.is_ascii_digit())
                && ctx.username().bytes().all(|b| b.is_ascii_digit())
                && username != ctx.username()
            {
                return Err(Error::IdentityMismatch);
            }
            return Ok(());
        }
        Some(Service::Jwxt) => &data["datas"]["userId"],
        Some(Service::Lms | Service::LmsNew) => {
            if !data["id"].as_u64().is_some_and(|v| v > 0)
                && !data["id"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.trim() != "0")
            {
                return Err(Error::IdentityMissing);
            }
            &data["user_no"]
        }
    };
    if let Some(number) = number.as_str() {
        ctx.check_student_number(number)
    } else if let Some(number) = number.as_u64().filter(|v| *v > 0) {
        ctx.check_student_number(&number.to_string())
    } else {
        Err(Error::IdentityMissing)
    }
}

async fn probe(
    ctx: &AccountContext,
    route: &RouteSession,
    mode: AccessMode,
    target: Option<Service>,
) -> Result<bool> {
    let url = target.map_or(WEBVPN_USER_INFO, |s| s.urls().1);
    let response = send(
        route.client.get(address(mode, &Url::parse(url).unwrap())?),
        "身份校验",
    )
    .await?;
    if response.status() == 401 || login_redirect(&response) {
        return Ok(false);
    }
    let bytes = body(response, "身份校验", 1024 * 1024).await?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidJson)?;
    if expired_json(&data) {
        return Ok(false);
    }
    validate_identity(ctx, target, &data)?;
    Ok(true)
}

async fn establish(
    ctx: &AccountContext,
    route: &RouteSession,
    mode: AccessMode,
    target: Option<Service>,
) -> Result<()> {
    if probe(ctx, route, mode, target)
        .await
        .map_err(|error| match error {
            Error::Network(_) => Error::ProbeUnavailable,
            other => other,
        })?
    {
        return Ok(());
    }
    let entry = target.map_or(WEBVPN, |s| s.urls().0);
    // 不同站点可以并行探测，但同一通道的 CAS 表单共享 Cookie，不并行提交。
    let _guard = route.cas.lock().await;
    cas::login(&route.client, ctx, mode, Url::parse(entry).unwrap()).await?;
    if probe(ctx, route, mode, target).await? {
        Ok(())
    } else {
        Err(Error::SessionExpired)
    }
}

pub(crate) async fn prepare(
    ctx: &AccountContext,
    route: &RouteSession,
    mode: AccessMode,
    site: Option<Service>,
) -> Result<()> {
    if mode == AccessMode::WebVpn {
        route
            .ensure(None, establish(ctx, route, AccessMode::Direct, None))
            .await?;
    }
    if let Some(site) = site {
        route
            .ensure(Some(site), establish(ctx, route, mode, Some(site)))
            .await?;
    }
    Ok(())
}

impl AccountContext {
    /// 提前准备网关，已建立的会话直接复用。
    pub async fn login_webvpn(&self) -> Result<()> {
        prepare(
            self,
            &self.route(AccessMode::WebVpn),
            AccessMode::WebVpn,
            None,
        )
        .await
    }

    /// 按通道预热一个站点。仅在身份接口确认登录后记录为已认证。
    pub async fn ensure_login(&self, mode: AccessMode, site: Service) -> Result<()> {
        prepare(self, &self.route(mode), mode, Some(site)).await
    }

    /// 顺序预热，复用同一通道的网关和 CAS 会话。遇到交互或错误立即返回。
    pub async fn warm_up(&self, mode: AccessMode, sites: &[Service]) -> Result<()> {
        let route = self.route(mode);
        for &site in sites {
            prepare(self, &route, mode, Some(site)).await?;
        }
        Ok(())
    }

    /// 强制联网检查，不主动提交密码。
    pub async fn verify(&self, mode: AccessMode, site: Service) -> Result<AuthState> {
        let route = self.route(mode);
        let generation = route.generation(Some(site));
        let verified = probe(self, &route, mode, Some(site)).await;
        match verified {
            Ok(true) => return Ok(AuthState::Authenticated),
            Err(Error::IdentityMismatch | Error::IdentityMissing) | Ok(false) => {}
            Err(e) => return Err(e),
        }
        if let Some(id) = generation {
            route.expire(Some(site), &id);
        }
        verified.map(|_| AuthState::Expired)
    }
}

impl AccountContext {
    /// 串行执行扩展站点的 SSO 跳转，与内置登录共用通道锁。
    /// 先完成预登录，操作中只能使用关闭自动登录的请求，避免重入。
    pub async fn with_sso<T>(
        &self,
        mode: AccessMode,
        operation: impl std::future::Future<Output = T>,
    ) -> T {
        let route = self.route(mode);
        let _guard = route.cas.lock().await;
        operation.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_evidence_excludes_service_failures_and_unrelated_redirects() {
        let reply = |code: u16, location: &str| -> Response {
            ::http::Response::builder()
                .status(code)
                .header("location", location)
                .body("")
                .unwrap()
                .into()
        };
        let cas = "https://login.xjtu.edu.cn/cas/login";
        assert!(login_redirect(&reply(302, cas)));
        for code in [403, 429, 502] {
            assert!(!login_redirect(&reply(code, cas)));
        }
        assert!(!login_redirect(&reply(
            302,
            "https://login.xjtu.edu.cn.other.invalid/cas/login"
        )));
        assert!(!login_redirect(&reply(
            302,
            "https://lms.xjtu.edu.cn/attachment"
        )));
        assert!(expired_json(
            &serde_json::json!({"success":false,"url":"/login"})
        ));
        assert!(!expired_json(
            &serde_json::json!({"success":false,"message":"busy"})
        ));
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::Account;
    use serde_json::json;

    fn account(login: &str) -> crate::AccountContextBuilder {
        AccountContext::builder(Account::new(login, "synthetic".into()).unwrap())
            .device_name("fixture")
    }

    #[test]
    fn numeric_login_is_checked_and_missing_is_distinct_from_mismatch() {
        let ctx = account("001").build().unwrap();
        validate_identity(&ctx, Some(Service::Lms), &json!({"id":9,"user_no":"001"})).unwrap();
        for (site, data) in [
            (Service::Lms, json!({"id":9})),
            (Service::LmsNew, json!({"id":9,"user_no":" "})),
            (Service::Lms, json!({"id":0,"user_no":"001"})),
            (Service::Jwxt, json!({"datas":{}})),
        ] {
            assert!(matches!(
                validate_identity(&ctx, Some(site), &data),
                Err(Error::IdentityMissing)
            ));
        }
        for (site, data) in [
            (Some(Service::Lms), json!({"id":9,"user_no":"002"})),
            (Some(Service::Jwxt), json!({"datas":{"userId":"1"}})),
            (None, json!({"data":{"username":"002"}})),
        ] {
            assert!(matches!(
                validate_identity(&ctx, site, &data),
                Err(Error::IdentityMismatch)
            ));
        }
        validate_identity(&ctx, None, &json!({"username":"gateway-alias"})).unwrap();
    }

    #[test]
    fn alias_can_be_pinned_before_first_login() {
        let ctx = account("alias")
            .expected_student_number("123")
            .build()
            .unwrap();
        assert!(matches!(
            ctx.check_student_number("456"),
            Err(Error::IdentityMismatch)
        ));
        validate_identity(&ctx, Some(Service::Jwxt), &json!({"datas":{"userId":123}})).unwrap();
        assert!(
            account("alias")
                .expected_student_number(" ")
                .build()
                .is_err()
        );
    }

    #[test]
    fn concurrent_alias_observations_cannot_bind_two_people() {
        let ctx = account("alias").build().unwrap();
        let gate = std::sync::Barrier::new(2);
        let winner = std::thread::scope(|scope| {
            let check = |n: &str| {
                gate.wait();
                ctx.clone().check_student_number(n)
            };
            let a = scope.spawn(move || check("A"));
            let b = scope.spawn(move || check("B"));
            match (a.join().unwrap(), b.join().unwrap()) {
                (Ok(()), Err(Error::IdentityMismatch)) => "A",
                (Err(Error::IdentityMismatch), Ok(())) => "B",
                _ => panic!("different identities must not both be admitted"),
            }
        });
        ctx.clear_session(AccessMode::Direct).unwrap();
        ctx.clear_session(AccessMode::WebVpn).unwrap();
        ctx.check_student_number(winner).unwrap();
        let other = if winner == "A" { "B" } else { "A" };
        assert!(matches!(
            ctx.check_student_number(other),
            Err(Error::IdentityMismatch)
        ));
        account("alias")
            .build()
            .unwrap()
            .check_student_number(other)
            .unwrap();
    }

    #[test]
    fn only_profile_endpoints_require_student_fields() {
        assert_eq!(
            identity_endpoint(&Url::parse(&format!("{LMS_PROFILE}?format=json")).unwrap()),
            Some(Service::Lms)
        );
        for other in [
            "https://lms.xjtu.edu.cn/api/profile/other",
            "https://media.xjtu.edu.cn/api/profile",
            "https://jwxt.xjtu.edu.cn/jwapp/sys/other",
        ] {
            assert_eq!(identity_endpoint(&Url::parse(other).unwrap()), None);
        }
    }
}
