use super::*;
use crate::{AccessPolicy, Account, AccountContext};
use serde_json::json;

#[test]
fn only_verified_anonymous_targets_are_built() {
    let allowed = [
        54, 55, 56, 57, 58, 59, 60, 63, 64, 65, 95, 101, 112, 113, 114,
    ];
    for id in 1..=114 {
        let req = get(id);
        assert_eq!(req.is_ok(), allowed.contains(&id), "op {id}");
        if let Ok(r) = req {
            let r = r.build().unwrap();
            assert_eq!(r.method(), reqwest::Method::GET);
            assert_eq!(r.url().as_str(), registry::url(id));
            assert!(r.headers().is_empty());
        }
    }
}

#[tokio::test]
async fn entry_points_do_not_depend_on_account_preferences() {
    let ctx = AccountContext::builder(Account::new("sample", "synthetic".into()).unwrap())
        .visitor_id("test-device")
        .user_agent("account-specific")
        .build()
        .unwrap();
    let svc = ctx.services().policy(AccessPolicy::WebVpn);
    let anonymous = PublicServices::new();
    for channel in [
        Channel::Dean,
        Channel::Graduate,
        Channel::DeanCourse,
        Channel::DeanCompetition,
        Channel::DeanExam,
        Channel::Student,
        Channel::Network,
    ] {
        let left = anonymous
            .notices()
            .page_request(channel, None)
            .unwrap()
            .1
            .build()
            .unwrap();
        let right = svc
            .notices()
            .page_request(channel, None)
            .unwrap()
            .1
            .build()
            .unwrap();
        assert_eq!(left.url(), right.url());
        assert_eq!(left.headers(), right.headers());
        assert!(left.headers().is_empty());
        assert!(right.url().scheme() == "https");
    }
}

#[tokio::test]
async fn cookies_are_not_persisted_and_redirects_are_stopped() {
    use axum::{
        Router,
        http::{HeaderMap, StatusCode, header},
        routing::get as route,
    };
    let app = Router::new()
        .route(
            "/cookie",
            route(|headers: HeaderMap| async move {
                assert!(!headers.contains_key(header::COOKIE));
                assert!(!headers.contains_key(header::AUTHORIZATION));
                assert_eq!(headers[header::USER_AGENT], "xjtu-login-core");
                ([(header::SET_COOKIE, "test=fixture; Path=/")], "ok")
            }),
        )
        .route(
            "/redirect",
            route(|| async { (StatusCode::FOUND, [(header::LOCATION, "/cookie")]) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = client().unwrap();
    for _ in 0..2 {
        assert_eq!(
            read(client.get(format!("http://{addr}/cookie")))
                .await
                .unwrap(),
            b"ok"
        );
    }
    assert!(matches!(
        read(client.get(format!("http://{addr}/redirect"))).await,
        Err(Error::Authorization(_))
    ));
    server.abort();
}

#[test]
fn notices_are_unique_and_same_origin() {
    let page = parse_notice_page(
        Channel::Dean,
        "https://dean.xjtu.edu.cn/jxxx/jxtz2.htm",
        r#"
        <ul>
          <li><a href="/info/1.htm" title="First"><i>[培养方案]</i>First</a><span>2026-12-20</span></li>
          <li><a href="/info/1.htm#fragment">duplicate</a></li>
          <li><a href="https://foreign.invalid/info/1.htm">foreign</a></li>
          <li><a href="https://name@dean.xjtu.edu.cn/info/2.htm">user</a></li>
          <li><a href="/search?key=info/">false match</a></li>
        </ul>
        <a href="jxtz2/624.htm" class="Next">下页</a>"#,
    )
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title, "First");
    assert_eq!(page.items[0].category.as_deref(), Some("培养方案"));
    assert_eq!(page.items[0].date.as_deref(), Some("2026-12-20"));
    assert_eq!(page.next_page, Some(624));
    assert!(
        parse_notice_page(
            Channel::Dean,
            "https://dean.xjtu.edu.cn/jxxx/jxtz2.htm",
            "<form>Login</form>"
        )
        .is_err()
    );
}

#[test]
fn parsers_distinguish_missing_data_from_empty() {
    assert!(
        parse_lines(json!({"success":"true","data":[]}))
            .unwrap()
            .is_empty()
    );
    assert!(parse_lines(json!({"success":true})).is_err());
    assert!(parse_lines(json!({"success":false,"data":[]})).is_err());
    let data = directory::parse_departments(
        json!({"e":0,"d":{"categories":[],"departments":[{"status":1},{"status":0}]}}),
    )
    .unwrap();
    assert_eq!(data["departments"].as_array().unwrap().len(), 1);
    assert!(directory::parse_departments(json!({"e":0,"d":{}})).is_err());
    assert_eq!(
        venues::parse_projects(json!({"object":[{"id":"2","name":"场地"}]})).unwrap()[0].id,
        2
    );
    assert!(venues::parse_projects(json!({"object":[{"id":"0","name":"场地"}]})).is_err());
}

#[test]
fn rule_content_ignores_scripts() {
    let rules =
        "乐跑规则。跑步打卡需要满足有效距离、有效次数、配速和里程的要求。晨跑请注意运动安全。";
    assert_eq!(
        parse_rules(&format!("<p>{rules}</p><script>ignored()</script>")).unwrap(),
        rules
    );
    assert!(parse_rules(&format!("<script>{rules}</script><p>登录</p>")).is_err());
}

#[tokio::test]
async fn invalid_parameters_stop_before_transport() {
    assert!(matches!(textbooks(" ", 1).await, Err(Error::Input(_))));
    assert!(matches!(textbooks("Rust", 0).await, Err(Error::Input(_))));
    assert!(matches!(
        PublicServices.venues().projects(0).await,
        Err(Error::Input(_))
    ));
}
