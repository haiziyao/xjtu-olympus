//! The library completes OAuth with a cookie, not a ticket at the seat URL.
use crate::{AccessMode, AccountContext, Error, Result, auth, http::origin_is};
use std::sync::Arc;
use url::Url;

const HOST: &str = "http://rg.lib.xjtu.edu.cn:8086";
const ENTRY: &str = "http://rg.lib.xjtu.edu.cn:8086/seat/";

fn redirect(next: &mut Url, reopened: &mut bool) -> Result<()> {
    // The library issues a plain HTTP OAuth URL. Never contact that endpoint over HTTP.
    if origin_is(next, "http://org.xjtu.edu.cn") {
        next.set_scheme("https")
            .map_err(|_| Error::UnsupportedRoute)?;
    }
    if !origin_is(next, HOST) {
        // CAS will check its own trusted origins after this step.
        return Ok(());
    }
    // Booking and cancellation are GETs too. Never follow them during sign-in.
    match next.path() {
        "/auth/login/" if next.fragment().is_none() => Ok(()),
        "/seat/" if next.as_str() == ENTRY => Ok(()),
        "/" if next.query().is_none() && next.fragment().is_none() && !*reopened => {
            *reopened = true;
            next.set_path("/seat/");
            Ok(())
        }
        _ => Err(Error::UnsupportedRoute),
    }
}

pub(super) async fn resume(
    ctx: &AccountContext,
    generation: &std::sync::Weak<crate::session::RouteSession>,
) -> Result<()> {
    let mode = AccessMode::WebVpn;
    let route = ctx.route(mode);
    if !generation.ptr_eq(&Arc::downgrade(&route)) {
        return Err(Error::SessionExpired);
    }
    auth::prepare(ctx, &route, mode, None).await?;
    let _guard = route.cas.lock().await;
    if !Arc::ptr_eq(&route, &ctx.route(mode)) {
        return Err(Error::SessionExpired);
    }
    let mut reopened = false;
    let landing = auth::follow(
        &route.client,
        &route.client,
        ctx,
        &mut crate::routing::Choice::fixed(mode),
        Url::parse(ENTRY).unwrap(),
        None,
        |next| redirect(next, &mut reopened),
    )
    .await?;
    match landing {
        auth::Landing::Page(url)
            if url.as_str() == ENTRY && Arc::ptr_eq(&route, &ctx.route(mode)) =>
        {
            Ok(())
        }
        _ => Err(Error::SessionExpired),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_returns_to_seat_once() {
        let mut reopened = false;
        let mut org =
            Url::parse("http://org.xjtu.edu.cn/openplatform/oauth/authorize?state=example")
                .unwrap();
        redirect(&mut org, &mut reopened).unwrap();
        assert_eq!(org.scheme(), "https");
        let mut callback = Url::parse(&format!("{HOST}/auth/login/?code=sample")).unwrap();
        redirect(&mut callback, &mut reopened).unwrap();
        let mut root = Url::parse(HOST).unwrap();
        redirect(&mut root, &mut reopened).unwrap();
        assert_eq!(root.as_str(), ENTRY);
        assert!(redirect(&mut Url::parse(HOST).unwrap(), &mut reopened).is_err());
    }

    #[test]
    fn auth_does_not_follow_mutations() {
        for path in [
            "/my/?cancel=1&ri=123",
            "/seat/?kid=A01&sp=a",
            "/?cancel=1",
            "/seat/#bad",
        ] {
            assert!(
                redirect(
                    &mut Url::parse(&format!("{HOST}{path}")).unwrap(),
                    &mut false
                )
                .is_err()
            );
        }
    }
}
