//! 仅测试构建启用。每行只输出可公开的统计字段，不打印响应、地址或底层错误。
use super::*;
use crate::{
    Response,
    endpoints::{CAS, WEBVPN},
    http::{location, origin_is},
};
use serde_json::json;
use std::cell::Cell;

tokio::task_local! { static ATTEMPTS: Cell<[usize;2]>; }
pub(super) fn record_attempt(mode: AccessMode) {
    let _ = ATTEMPTS.try_with(|counts| {
        let mut values = counts.get();
        values[usize::from(mode == WebVpn)] += 1;
        counts.set(values);
    });
}

fn latency(samples: &mut [Duration]) -> serde_json::Value {
    if samples.is_empty() {
        return serde_json::Value::Null;
    }
    samples.sort_unstable();
    let pct = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1].as_micros();
    json!({"p50":pct(50), "p95":pct(95), "p99":pct(99), "max":pct(100)})
}

fn emit(mut row: serde_json::Value) {
    row["schema"] = json!(1);
    row["os"] = json!(std::env::consts::OS);
    row["arch"] = json!(std::env::consts::ARCH);
    row["core"] = json!(env!("CARGO_PKG_VERSION"));
    println!("BENCH {row}");
}

#[tokio::test]
#[ignore = "local benchmark: run with --ignored --nocapture"]
async fn routing_benchmark() {
    let n = std::env::var("CORE_BENCH_N").map_or(3000, |s| s.parse::<usize>().unwrap());
    assert!((1..=10000).contains(&n));
    for offsite in [false, true] {
        let f = Fixture::new(offsite).await;
        let ctx = context();
        let manual = if offsite {
            AccessPolicy::WebVpn
        } else {
            AccessPolicy::Direct
        };
        for (policy, cache) in [
            (manual, "manual"),
            (AccessPolicy::Auto, "cold"),
            (AccessPolicy::Auto, "warm"),
        ] {
            let c = ctx.requester().auto_login(false).policy(policy);
            let cold = cache == "cold";
            let before = f.counts();
            let mut success = Vec::new();
            let mut failure = Vec::new();
            for _ in 0..n {
                if cold {
                    ctx.clear_route_preferences();
                }
                let start = Instant::now();
                let result = MOCK.scope(f.clone(), c.get(TARGET).send_json()).await;
                if result.is_ok_and(|v| v["ok"] == true) {
                    success.push(start.elapsed());
                } else {
                    failure.push(start.elapsed());
                }
            }
            let after = f.counts();
            let cost: [usize; 3] = std::array::from_fn(|i| after[i] - before[i]);
            emit(json!({
                "suite": "loopback",
                "scenario": if offsite { "refused" } else { "reachable" },
                "policy": format!("{policy:?}"),
                "cache": cache,
                "samples": n,
                "success": success.len(),
                "success_rate": success.len() as f64 / n as f64,
                "latency_us": latency(&mut success),
                "failure_us": latency(&mut failure),
                "direct_attempts": cost[0],
                "vpn_attempts": cost[1],
                "http_received": cost[2],
                "extra_attempts": (cost[0] + cost[1]).saturating_sub(n),
            }));
            assert_eq!(success.len(), n);
            assert_eq!(
                cost,
                if offsite {
                    [if cold { n } else { 0 }, n, n]
                } else {
                    [n, 0, n]
                }
            );
        }
    }
}

fn valid_cas(response: &Response, site: SsoSite) -> bool {
    let Ok(url) = location(response) else {
        return false;
    };
    let mut services = url.query_pairs().filter(|(k, _)| k == "service");
    response.status().as_u16() == 302
        && origin_is(&url, CAS)
        && url.path() == "/cas/login"
        && services.next().is_some_and(|(_, s)| {
            Url::parse(&s).is_ok_and(|cb| site.accepts(&cb) && cb.path() == "/cas/callback")
        })
        && services.next().is_none()
}

fn classify(response: &Response, site: Option<SsoSite>) -> &'static str {
    if response.status().is_redirection()
        && location(response).is_ok_and(|u| origin_is(&u, WEBVPN) && u.path() == "/login")
    {
        return "gateway_login";
    }
    if let Some(site) = site {
        return if valid_cas(response, site) {
            "expected_cas"
        } else {
            "unexpected_response"
        };
    }
    // 图书馆和评教的匿名入口没有可靠的身份契约，只报告传输结果。
    if response.status().is_redirection() {
        "redirect_unverified"
    } else {
        "http_unverified"
    }
}

#[tokio::test]
#[ignore = "anonymous live traffic requires explicit opt-in"]
async fn anonymous_entries() {
    if std::env::var("CORE_BENCH_LIVE").as_deref() != Ok("anonymous") {
        return;
    }
    let bk = SsoSite::Undergraduate;
    let yjs = SsoSite::Postgraduate;
    for (name, site, url) in [
        ("undergraduate", Some(bk), bk.entry_url()),
        ("postgraduate", Some(yjs), yjs.entry_url()),
        (
            "library",
            None,
            Url::parse("http://rg.lib.xjtu.edu.cn:8086/seat/").unwrap(),
        ),
        (
            "evaluation",
            None,
            Url::parse("http://gste.xjtu.edu.cn/login.do").unwrap(),
        ),
    ] {
        let mut auto = None;
        for (policy, cache) in [
            (AccessPolicy::Direct, "manual"),
            (AccessPolicy::WebVpn, "manual"),
            (AccessPolicy::Auto, "cold"),
            (AccessPolicy::Auto, "repeat"),
        ] {
            let ctx = auto.take().unwrap_or_else(|| {
                AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
                    .user_agent("HTTP-Client")
                    .visitor_id("test")
                    .timeout(Duration::from_secs(8))
                    .build()
                    .unwrap()
            });
            ctx.forget_password();
            let c = ctx.requester().policy(policy).auto_login(false);
            let (result, counts, elapsed) = ATTEMPTS
                .scope(Cell::default(), async {
                    let start = Instant::now();
                    let result = c.get(url.as_str()).send().await;
                    (result, ATTEMPTS.with(Cell::get), start.elapsed())
                })
                .await;
            let response = result.as_ref().ok();
            let outcome = response.map_or("transport_error", |r| classify(r, site));
            let mode = response
                .and_then(|r| r.extensions().get::<AccessMode>())
                .map(|m| format!("{m:?}"));
            emit(json!({
                "suite": "anonymous",
                "scenario": name,
                "cache": cache,
                "policy": format!("{policy:?}"),
                "mode": mode,
                "outcome": outcome,
                "status": response.map(|r|r.status().as_u16()),
                "samples": 1,
                "success": site.map(|_|usize::from(outcome == "expected_cas")),
                "elapsed_us": elapsed.as_micros(),
                "direct_attempts": counts[0],
                "vpn_attempts": counts[1],
                "extra_attempts": (counts[0] + counts[1]).saturating_sub(1),
            }));
            if cache == "cold" {
                auto = Some(ctx);
            }
            if response.is_some_and(|r| r.status().as_u16() == 429) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

struct DelayedDns(Duration, std::net::SocketAddr);
impl reqwest::dns::Resolve for DelayedDns {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let Self(delay, addr) = *self;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs)
        })
    }
}

#[tokio::test]
#[ignore = "local connection budget sweep"]
async fn timeout_sweep() {
    let fixture = Fixture::new(false).await;
    let addr = fixture.direct.socket_addrs(|| None).unwrap()[0];
    let mut cases = tokio::task::JoinSet::new();
    for ms in [250, 500, 750, 1000, 1500, 2000, 3000] {
        for delay in [30, 400, 650, 900, 1250, 1800, 2500, 5000] {
            cases.spawn(async move {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .connect_timeout(Duration::from_millis(ms))
                    .dns_resolver(Arc::new(DelayedDns(Duration::from_millis(delay), addr)))
                    .build()
                    .unwrap();
                let start = Instant::now();
                let result = client.get("http://bench.invalid/").send().await;
                let elapsed = start.elapsed();
                let fallback = result.as_ref().is_err_and(unavailable);
                assert!(fallback || result.is_ok_and(|r| r.status().is_success()));
                (ms, delay, fallback, elapsed)
            });
        }
    }
    let mut rows = vec![];
    while let Some(row) = cases.join_next().await {
        rows.push(row.unwrap());
    }
    rows.sort_unstable();
    for (ms, delay, fallback, elapsed) in rows {
        emit(json!({
            "suite": "timeout",
            "connect_ms": ms,
            "dns_delay_ms": delay,
            "eligible_for_fallback": fallback,
            "elapsed_us": elapsed.as_micros(),
        }));
    }
}

#[test]
fn nearest_rank_and_empty_samples() {
    assert!(latency(&mut []).is_null());
    let mut values: Vec<_> = (1..=100).rev().map(Duration::from_micros).collect();
    assert_eq!(
        latency(&mut values),
        json!({"p50":50,"p95":95,"p99":99,"max":100})
    );
}

#[tokio::test]
#[ignore = "anonymous prewarming requires explicit opt-in"]
async fn anonymous_prewarm() {
    if std::env::var("CORE_BENCH_LIVE").as_deref() != Ok("prewarm") {
        return;
    }
    use RouteTarget::*;
    let ctx = context();
    ctx.forget_password();
    for target in [Undergraduate, Postgraduate, Library, Evaluation] {
        for cache in ["cold", "repeat"] {
            let (mode, counts, elapsed) = ATTEMPTS
                .scope(Cell::default(), async {
                    let start = Instant::now();
                    let result = ctx.prewarm(&[target]).await;
                    let mode = result[0].1.as_ref().ok().map(|mode| format!("{mode:?}"));
                    (mode, ATTEMPTS.with(Cell::get), start.elapsed())
                })
                .await;
            emit(json!({
                "suite":"prewarm", "scenario":format!("{target:?}"), "cache":cache,
                "mode":mode, "direct_attempts":counts[0], "vpn_attempts":counts[1],
                "elapsed_us":elapsed.as_micros()
            }));
            if mode.is_none() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(ctx.gateway_state(), crate::AuthState::Uninitialized);
}

#[tokio::test]
#[ignore = "local slow-proxy latency distribution"]
async fn slow_proxy_benchmark() {
    use super::hedge_tests::{ENTRY, GATEWAY, endpoint};
    const N: usize = 100;
    let mock = Fixture {
        direct: endpoint(5000, reqwest::StatusCode::BAD_GATEWAY, "/").await,
        vpn: endpoint(60, reqwest::StatusCode::FOUND, GATEWAY).await,
        attempts: Default::default(),
        hits: Default::default(),
    };
    let mut success = Vec::new();
    let mut failure = Vec::new();
    for _ in 0..N / 10 {
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let client = context().requester().auto_login(false);
            tasks.spawn(MOCK.scope(mock.clone(), async move {
                let start = Instant::now();
                let response = client.get(ENTRY).send().await;
                let ok = response.is_ok_and(|r| {
                    r.extensions().get::<AccessMode>() == Some(&WebVpn)
                        && classify(&r, None) == "gateway_login"
                });
                (start.elapsed(), ok)
            }));
        }
        while let Some(row) = tasks.join_next().await {
            let (d, ok) = row.unwrap();
            if ok {
                success.push(d);
            } else {
                failure.push(d);
            }
        }
    }
    let counts = mock.counts();
    let times = latency(&mut success);
    emit(json!({"suite":"hedge", "samples":N,"success":success.len(),
        "latency_us":times,"failure_us":latency(&mut failure),
        "direct_attempts":counts[0], "vpn_attempts":counts[1],"extra_attempts":counts[0]+counts[1]-N}));
    assert_eq!(success.len(), N);
    assert_eq!(counts, [N, 2 * N, 0]);
    assert!(times["p95"].as_u64().unwrap() <= 1_000_000);
    assert!(times["p99"].as_u64().unwrap() <= 1_500_000);
}
