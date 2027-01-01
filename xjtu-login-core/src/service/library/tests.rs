use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

const EMPTY: &str = "<div>暂无预约</div>";
const TICKET: &str = r#"<div class="well"><h3><hr>西区&nbsp;001</h3><div class="cta-button"><h3>待入馆</h3><button onclick="showConfirmModal('确认','cancel','1234')"></button></div></div><div class="notwell"><button onclick="showConfirmModal('确认','cancel','6789')"></button></div>"#;
const AREAS: &str = r#"{"sp":{"west":"西区"}}"#;
const FREE: &str = r#"{"seat":{"001":0,"002":1}}"#;
const BUSY: &str = r#"{"seat":{"001":1}}"#;
struct Fake<'a> {
    notice: Option<&'a str>,
    reads: RefCell<VecDeque<&'a str>>,
    writes: RefCell<Vec<String>>,
}
fn fake(replies: &[&'static str]) -> Fake<'static> {
    Fake {
        notice: None,
        reads: RefCell::new(replies.iter().copied().collect()),
        writes: RefCell::default(),
    }
}
impl Site for Fake<'_> {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String> {
        match path {
            MY | "/seat/my/" | "/seat/my" => assert!(params.is_empty()),
            "/qspace" => assert_eq!(params, [("lang", "zh"), ("floor", "xingqing4floor")]),
            "/qseat" => assert_eq!(params, [("sp", "west")]),
            _ => panic!("unexpected endpoint"),
        }
        self.reads
            .borrow_mut()
            .pop_front()
            .map(str::to_owned)
            .ok_or("Unavailable")
    }
    async fn send_once(&self, path: &str, params: &[(&str, &str)]) -> Option<String> {
        self.writes.borrow_mut().push(format!(
            "{}?{}",
            path,
            params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&")
        ));
        self.notice.and_then(notice::parse)
    }
}
fn prepare() -> Value {
    json!({"action":"prepare","floor":"xingqing4floor","area":"west","seat":"001"})
}
fn confirm() -> Value {
    json!({"action":"confirm","confirmed":true,"token":1})
}

#[test]
fn parse_only_current_card_and_its_actions() {
    let t = parse_current(TICKET).unwrap().unwrap();
    assert_eq!(
        t.controls.ids.get(&Operation::Cancel).map(String::as_str),
        Some("1234")
    );
    assert_eq!(t.seat, "001");
    assert_eq!(t.area, "西区");
    assert_eq!(t.status, "待入馆");
    assert!(!t.summary().to_string().contains("1234"));
    assert_eq!(
        parse_current(&TICKET.replace("'cancel'", "'leave'"))
            .unwrap()
            .unwrap()
            .controls
            .ids
            .get(&Operation::Cancel),
        None
    );
    for html in [
        "",
        "<input type=password>暂无预约",
        "<div class=well>暂无预约</div>",
        "<div class=notwell>历史</div>",
    ] {
        assert!(parse_current(html).is_err());
    }
    assert!(parse_current(&TICKET.repeat(2)).is_err());
}
#[tokio::test]
async fn fresh_checks_then_single_submission_and_readback() {
    let mut s = State::default();
    let site = fake(&[AREAS, FREE, EMPTY, AREAS, FREE, EMPTY, TICKET]);
    let preview = s.call(&site, &prepare()).await.unwrap();
    assert_eq!(preview["token"], 1);
    assert!(site.writes.borrow().is_empty());
    assert_eq!(s.call(&site, &confirm()).await.unwrap()["result"], "booked");
    assert_eq!(s.call(&site, &confirm()).await, Err("LibraryExpired"));
    assert_eq!(*site.writes.borrow(), ["/seat/?kid=001&sp=west"]);
}
#[tokio::test]
async fn confirmation_must_be_explicit_current_and_unused() {
    for bad in [
        json!({"action":"confirm","token":1}),
        json!({"action":"confirm","confirmed":true,"token":2}),
        confirm(),
    ] {
        let mut s = State::default();
        let site = fake(&[AREAS, FREE, EMPTY]);
        s.call(&site, &prepare()).await.unwrap();
        if bad == confirm() {
            s.draft.as_mut().unwrap().expires = Instant::now();
        }
        assert_eq!(s.call(&site, &bad).await, Err("LibraryExpired"));
        assert!(site.writes.borrow().is_empty());
    }
}
#[tokio::test]
async fn races_never_switch_or_cancel_other_seats() {
    for changes in [
        &[AREAS, BUSY][..],
        &[AREAS, FREE, TICKET],
        &[AREAS, FREE, "<html/>"],
        &[r#"{"sp":{"west":"东区"}}"#, FREE, EMPTY],
    ] {
        let mut s = State::default();
        let site = fake(&[AREAS, FREE, EMPTY]);
        s.call(&site, &prepare()).await.unwrap();
        let site = fake(changes);
        assert!(s.call(&site, &confirm()).await.is_err());
        assert!(site.writes.borrow().is_empty());
    }
    let mut s = State::default();
    let site = fake(&[TICKET, EMPTY]);
    s.call(&site, &json!({"action":"prepareCancel"}))
        .await
        .unwrap();
    assert_eq!(s.call(&site, &confirm()).await, Err("LibraryChanged"));
    assert!(site.writes.borrow().is_empty());
}
#[tokio::test]
async fn only_server_supplied_cancel_id_and_verified_empty_state() {
    let mut s = State::default();
    let site = fake(&[TICKET, TICKET, EMPTY]);
    s.call(&site, &json!({"action":"prepareCancel","ri":"33"}))
        .await
        .unwrap();
    assert_eq!(
        s.call(&site, &confirm()).await.unwrap()["result"],
        "cancelled"
    );
    assert_eq!(*site.writes.borrow(), ["/my/?cancel=1&ri=1234"]);
}
#[tokio::test]
async fn missing_or_wrong_readback_is_unknown_never_replayed() {
    for after in [
        None,
        Some(EMPTY),
        Some(r#"<div class="well"><hr>东区&nbsp;001</div>"#),
    ] {
        let mut s = State::default();
        let site = fake(&[AREAS, FREE, EMPTY, AREAS, FREE, EMPTY]);
        site.reads.borrow_mut().extend(after);
        s.call(&site, &prepare()).await.unwrap();
        assert_eq!(s.call(&site, &confirm()).await, Err("LibraryUnknown"));
        assert_eq!(s.call(&site, &confirm()).await, Err("LibraryExpired"));
        assert_eq!(site.writes.borrow().len(), 1);
    }
}

#[tokio::test]
async fn snapshot_preserves_school_keys_and_never_infers_a_future_slot() {
    let mut s = State::default();
    let site = fake(&[AREAS, FREE]);
    let mut req = prepare();
    req["action"] = json!("snapshot");
    let view = s.call(&site, &req).await.unwrap();
    assert_eq!(view, json!({"area":"西区","free":["001"]}));
    let mut future = prepare();
    future["date"] = json!("2099-01-01");
    assert_eq!(s.call(&site, &future).await, Err("Rejected"));
    assert_eq!(s.call(&site, &confirm()).await, Err("LibraryExpired"));
    assert!(site.writes.borrow().is_empty());
}

#[test]
fn listings_exclude_invalid_areas_and_unavailable_seats() {
    let raw = r#"{"sp":{"west":" 西区 ","a&b":"东区","x":" ","y":null}}"#;
    assert_eq!(
        parse_areas(raw).unwrap(),
        json!([{"id":"west","name":"西区"}])
    );
    assert!(parse_areas(r#"{"sp":[]}"#).is_err());
    assert_eq!(parse_seats(FREE).unwrap(), ["001"]);
    assert!(parse_seats(r#"{"seat":{"001":"0"}}"#).is_err());
    assert!(parse_seats("<html>Login</html>").is_err());
}

#[tokio::test]
async fn admission_request_empty_state_allows_preview_only() {
    const PAGE: &str = "<h4>历史申请</h4><hr><center><p> 暂无入馆<span>申请</span>。 </p></center>";
    let site = fake(&[PAGE, AREAS, FREE, PAGE]);
    let mut s = State::default();
    assert!(s.call(&site, &json!({"action":"current"})).await.unwrap()["ticket"].is_null());
    let draft = s.call(&site, &prepare()).await.unwrap();
    assert_eq!(draft["seat"], "001");
    assert!(site.writes.borrow().is_empty());
    assert!(parse_current("<p>暂无入馆申请，请先登录</p>").is_err());
    assert!(parse_current("<input type=password><p>暂无入馆申请</p>").is_err());
    assert!(parse_current("<div class=well></div><p>暂无入馆申请</p>").is_err());
    assert!(parse_current(&format!("{TICKET}{PAGE}")).unwrap().is_some());
}

const PAST: &str = r#"<div class="notwell">
  <div class="cta-contents"><h3 class="cta-title">业务类型:&nbsp;预约座位<br>
  <hr>测试区&nbsp;T012</h3></div>
  <div class="cta-button"><h4>预约状态:</h4><h3>超时未入馆</h3></div>
</div>"#;

#[tokio::test]
async fn history_only_reaches_confirmation_without_submitting() {
    let site = fake(&[AREAS, FREE, PAST]);
    let mut state = State::default();
    let draft = state.call(&site, &prepare()).await.unwrap();
    assert_eq!(draft["seat"], "001");
    assert!(draft["token"].is_u64());
    assert!(site.writes.borrow().is_empty());
}

#[test]
fn history_requires_complete_final_records_and_never_masks_active_cards() {
    let cancelled = PAST.replace("超时未入馆", "已取消");
    assert!(
        parse_current(&format!("{PAST}{cancelled}"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        parse_current(&format!("{PAST}{TICKET}"))
            .unwrap()
            .unwrap()
            .seat,
        "001"
    );
    for page in [
        PAST.replace("超时未入馆", "待入馆"),
        PAST.replace("超时未入馆", "使用中"),
        PAST.replace("超时未入馆", "未知状态"),
        PAST.replace("T012", "???"),
        PAST.replace("预约座位", "其他业务"),
        format!("{PAST}<div class='well'></div>"),
        format!("{PAST}<div class='cta-contents'>其他记录</div>"),
        format!("{PAST}<div class='notwell'>历史</div>"),
        format!("{PAST}<a onclick=\"showConfirmModal('确认','cancel','123')\">取消</a>"),
    ] {
        assert_eq!(parse_current(&page), Err("LibraryUnknown"));
    }
    assert_eq!(
        parse_current(&format!("{PAST}<input type=password>")),
        Err("LibraryLogin")
    );
}

#[tokio::test]
async fn new_active_reservation_after_history_preview_prevents_write() {
    let site = fake(&[AREAS, FREE, PAST, AREAS, FREE, TICKET]);
    let mut state = State::default();
    state.call(&site, &prepare()).await.unwrap();
    assert_eq!(state.call(&site, &confirm()).await, Err("LibraryExisting"));
    assert!(site.writes.borrow().is_empty());
}

const VPN: &str = r#"<div class="well"><h3><hr>东区&nbsp;001</h3><a href="/updateseat/">我想换座</a><div class="cta-button"><h3>待入馆</h3><a onclick="eval(vpn_rewrite_js((function () { showConfirmModal(&#39;确认?&#39;, &#39;cancel&#39;, &#39;42&#39;); })))">取消预约</a></div></div>"#;
#[test]
fn vpn_controls_are_scoped_and_do_not_leak_ids() {
    let read = |raw: &str| parse_current(raw).unwrap().unwrap().summary();
    let t = read(VPN);
    assert_eq!(t["canCancel"], true);
    assert_eq!(t["canChange"], true);
    assert!(!t.to_string().contains("42"));
    let disabled = read(&VPN.replace("<a onclick", "<a class='disabled' onclick"));
    assert_eq!(disabled["canCancel"], false);
    assert_eq!(disabled["unrecognizedAction"], false);
    let bad = read(&VPN.replace("showConfirmModal", "other"));
    assert_eq!(bad["canCancel"], false);
    assert_eq!(bad["unrecognizedAction"], true);
    assert_eq!(
        read(&VPN.replace("); }", "); extra(); }"))["canCancel"],
        false
    );
    assert_eq!(read(TICKET)["canChange"], false);
}
#[tokio::test]
async fn change_uses_only_update_and_checks_both_keys() {
    for after in [TICKET, VPN, EMPTY] {
        let site = fake(&[VPN, AREAS, FREE, VPN, AREAS, FREE, VPN, after]);
        let mut s = State::default();
        let mut p = prepare();
        p["action"] = json!("prepareChange");
        let preview = s.call(&site, &p).await.unwrap();
        assert_eq!(preview["from"]["area"], "东区");
        assert!(site.writes.borrow().is_empty());
        let outcome = s.call(&site, &confirm()).await;
        if after == TICKET {
            assert_eq!(outcome.unwrap()["result"], "changed")
        } else {
            assert_eq!(outcome, Err("LibraryUnknown"))
        }
        assert_eq!(s.call(&site, &confirm()).await, Err("LibraryExpired"));
        assert_eq!(*site.writes.borrow(), ["/updateseat/?kid=001&sp=west"]);
    }
}
#[tokio::test]
async fn change_rechecks_existing_record_before_write() {
    let site = fake(&[VPN, AREAS, FREE, VPN, AREAS, FREE, EMPTY]);
    let mut s = State::default();
    let mut p = prepare();
    p["action"] = json!("prepareChange");
    s.call(&site, &p).await.unwrap();
    assert_eq!(s.call(&site, &confirm()).await, Err("LibraryChanged"));
    assert!(site.writes.borrow().is_empty());
}
#[tokio::test]
async fn only_live_operations_are_allowed() {
    for (page, action, param) in [
        ("ruguan1", "prepareCheckin", "firstruguan"),
        ("leave", "prepareLeave", "midleave"),
        ("return", "prepareReturn", "midreturn"),
    ] {
        let raw = VPN.replace("cancel", page);
        let after = VPN.replace("待入馆", "状态已变");
        let site = Fake {
            notice: None,
            reads: RefCell::new(VecDeque::from([
                VPN,
                raw.as_str(),
                raw.as_str(),
                after.as_str(),
            ])),
            writes: RefCell::default(),
        };
        let mut s = State::default();
        let p = json!({"action":action,"ri":"11"});
        assert_eq!(s.call(&site, &p).await, Err("LibraryNoAction"));
        s.call(&site, &p).await.unwrap();
        assert_eq!(
            s.call(&site, &confirm()).await.unwrap()["result"],
            "refreshed"
        );
        assert_eq!(*site.writes.borrow(), [format!("/my/?{param}=1&ri=42")]);
    }
}
#[test]
fn login_page_detected_only_for_reads() {
    let form = " <form><input type=password></form>";
    assert!(login_body("/qspace", form));
    assert!(login_body("/qseat", form));
    assert!(!login_body("/updateseat/", form));
    assert!(!login_body(SEAT, form));
    assert!(!login_body("/qseat", FREE));
    assert!(!login_body(MY, TICKET));
}

#[test]
fn change_control_belongs_to_library_even_when_rewritten() {
    let url = url::Url::parse(&format!("{BASE}/updateseat/")).unwrap();
    let rewritten = crate::webvpn::address(AccessMode::WebVpn, &url).unwrap();
    for (href, expected) in [
        (rewritten.as_str(), true),
        ("https://example.org/updateseat/", false),
        ("/updateseat/?kid=001", false),
    ] {
        let t = parse_current(&VPN.replace("/updateseat/", href))
            .unwrap()
            .unwrap();
        assert_eq!(t.controls.change, expected);
    }
}

#[tokio::test]
async fn alternate_record_routes_only_for_unrecognized_pages() {
    let site = fake(&["<body>redirect</body>", "<body>missing</body>", TICKET]);
    assert_eq!(current(&site).await.unwrap().unwrap().seat, "001");
    assert!(site.writes.borrow().is_empty());
    for page in [
        "<div class=well>broken</div>",
        "<div class=notwell>?</div><p>暂无预约</p>",
    ] {
        let site = fake(&[page, EMPTY]);
        assert_eq!(current(&site).await, Err("LibraryRecordFormat"));
        assert_eq!(site.reads.borrow().len(), 1);
        assert!(site.writes.borrow().is_empty());
    }
    assert_eq!(
        current(&fake(&["?", "?", "?"])).await,
        Err("LibraryRecordPage")
    );
}

#[test]
fn record_markup_variants() {
    let wrapped = TICKET.replace(
        "西区&nbsp;001",
        "<!--wrap--> <span>西区</span> <b>001</b><br>",
    );
    assert_eq!(
        parse_current(&wrapped).unwrap(),
        parse_current(TICKET).unwrap()
    );
    for status in ["已违约", "已失效", "超时取消", "已签退", "已退座"] {
        let card = PAST.replace(
            "<h3>超时未入馆",
            &format!("<h3 class='text-muted'>{status}"),
        );
        assert_eq!(parse_current(&format!("{PAST}{card}")), Ok(None));
    }
}

#[tokio::test]
async fn history_with_details_heading_still_checks_every_status() {
    let page = |extra: &str| {
        PAST.replace(
            "</h3></div>\n</div>",
            &format!("</h3>{extra}</div>\n</div>"),
        )
    };
    let details = "<h3><span>查</span><span>看</span><span>详情</span><span>信息</span></h3>";
    let history = page(details);
    assert!(history.contains(details));
    let site = Fake {
        notice: None,
        reads: RefCell::new(VecDeque::from([AREAS, FREE, history.as_str()])),
        writes: RefCell::default(),
    };
    State::default().call(&site, &prepare()).await.unwrap();
    assert!(site.writes.borrow().is_empty());
    assert_eq!(parse_current(&history), Ok(None));
    for invalid in [
        page("<h3>使用中</h3>"),
        page("<h3>查看详情信息 待入馆</h3>"),
        page(&format!("{details}<h3>待入馆</h3>")),
        history.replace("超时未入馆", "使用中"),
        history.replace("超时未入馆", "查看详情信息"),
    ] {
        assert_eq!(parse_current(&invalid), Err("LibraryUnknown"));
    }
    assert!(
        parse_current(&format!("{history}{TICKET}"))
            .unwrap()
            .is_some()
    );
}

#[test]
fn booking_notice_is_bounded_and_excludes_history_and_private_fields() {
    for (page, expected) in [
        (
            "<div class='alert alert-danger'>× 违规，暂停<b>预约</b>。</div>",
            "违规，暂停预约。",
        ),
        (
            "<script>alert('30 分钟内不能重复预约');</script>",
            "30 分钟内不能重复预约",
        ),
        (r#"{"msg":"该座位已被预约"}"#, "该座位已被预约"),
    ] {
        assert_eq!(notice::parse(page).as_deref(), Some(expected));
    }
    for page in [
        PAST,
        TICKET,
        "预约成功",
        "<p>预约失败 https://example.test</p>",
        "<p>预约失败 123456789</p>",
        "<div class='rules'>不能重复预约</div>",
        "<script>function example(){alert('禁止预约')}</script>",
        "<p>已有预约</p><p>座位已被占用</p>",
    ] {
        assert_eq!(notice::parse(page), None);
    }
}

#[tokio::test]
async fn confirm_never_replays_or_overrides_record_with_notice() {
    for after in [EMPTY, TICKET, "?"] {
        let mut site = fake(&[AREAS, FREE, EMPTY, AREAS, FREE, EMPTY, after]);
        site.notice = Some("<p>当前不在预约时间</p>");
        let mut state = State::default();
        state.call(&site, &prepare()).await.unwrap();
        let result = state.call(&site, &confirm()).await;
        match after {
            EMPTY => assert_eq!(
                result.unwrap(),
                json!({"result":"rejected","reason":"当前不在预约时间"})
            ),
            TICKET => assert_eq!(result.unwrap()["result"], "booked"),
            _ => assert_eq!(result, Err("LibraryUnknown")),
        }
        assert_eq!(state.call(&site, &confirm()).await, Err("LibraryExpired"));
        assert_eq!(site.writes.borrow().len(), 1);
    }
}

#[tokio::test]
async fn readback_flash_is_distinct_from_old_history_or_rules() {
    let flash = "<div role=alert>30 分钟内不能重复预约</div><div>暂无预约</div>";
    let site = fake(&[AREAS, FREE, EMPTY, AREAS, FREE, EMPTY, flash]);
    let mut state = State::default();
    state.call(&site, &prepare()).await.unwrap();
    let rejection = state.call(&site, &confirm()).await.unwrap();
    assert_eq!(rejection["reason"], "30 分钟内不能重复预约");
    assert_eq!(notice::flash("<p>30 分钟内不能重复预约</p>"), None);
    assert_eq!(site.writes.borrow().len(), 1);
}

#[test]
fn dedicated_alert_need_not_repeat_the_name_of_the_service() {
    for raw in [
        "操作超时！",
        "请于 2026-12-24 08:00 后再试。",
        "当前时段已结束。",
    ] {
        let html = format!(
            "<div class='alert alert-warning'><button>×</button><strong>{raw}</strong></div><p>请选择座位</p>"
        );
        assert_eq!(notice::parse(&html).as_deref(), Some(raw));
    }
    for html in [
        "<div class='alert alert-success'>提交成功</div>",
        "<div class='alert'>https://example.invalid/ 请登录</div>",
        "<div class='alert'>学号 12345678</div>",
        "<div class='alert'>请重新输入密码</div>",
    ] {
        assert!(notice::parse(html).is_none());
    }
}

#[test]
fn preserve_denial_without_trailing_contact_details() {
    let reason = "今日预约超时，暂停当天线上预约。";
    let html = format!(
        "<div class='alert alert-warning'><button>×</button>{reason}如有问题，可联系<a href='tel:00000000'>00000000</a></div>"
    );
    assert_eq!(notice::parse(&html).as_deref(), Some(reason));
    assert_eq!(notice::flash(&html).as_deref(), Some(reason));
    assert!(
        notice::parse("<div class='alert'>学号12345678预约超时。如有问题，请联系00000000</div>")
            .is_none()
    );
}

fn local_services() -> Services {
    crate::AccountContext::builder(crate::Account::new("sample", "example".into()).unwrap())
        .device_name("offline")
        .build()
        .unwrap()
        .services()
}

#[tokio::test]
async fn direct_policy_and_invalid_seats_fail_before_network() {
    let svc = local_services().policy(crate::AccessPolicy::Direct);
    let library = svc.library();
    assert_eq!(
        library.current().await,
        Err(ReservationError::UnsupportedRoute)
    );
    assert!(matches!(
        library.areas("xingqing2floor").await,
        Err(Error::UnsupportedRoute)
    ));
    for seat in [
        Seat::new("unknown", "west", "001"),
        Seat::new("xingqing4floor", "../", "001"),
        Seat::new("xingqing4floor", "west", "0&kid=1"),
    ] {
        assert!(matches!(
            library.prepare_booking(seat).await,
            Err(ReservationError::InvalidSeat)
        ));
    }
}

#[tokio::test]
async fn typed_draft_preview_hides_control_ids_and_cannot_cross_sessions() {
    let svc = local_services();
    let desk = svc.library().reservations();
    let site = fake(&[TICKET]);
    let action = Action::manage(&site, ReservationAction::Cancel)
        .await
        .unwrap();
    let draft = ReservationDraft::new(&Live::new(&svc), action);
    assert!(site.writes.borrow().is_empty());
    let preview = draft.preview();
    assert!(!format!("{preview:?}").contains("1234"));
    assert!(
        matches!(preview,ReservationPreview::Manage {action: ReservationAction::Cancel, current} if current.seat=="001")
    );
    svc.ctx.clear_session(AccessMode::WebVpn).unwrap();
    assert_eq!(draft.confirm().await, Err(ReservationError::Expired));
    assert_eq!(desk.handle(&confirm()).await["code"], "LibraryExpired");
}

#[tokio::test]
async fn typed_confirmation_uses_verified_record_and_preserves_unknown() {
    for after in [TICKET, "<html/>"] {
        let site = fake(&[AREAS, FREE, EMPTY, AREAS, FREE, EMPTY, after]);
        let area = Area::new("xingqing4floor", "west").unwrap();
        let action = Action::choose(&site, area, "001", false).await.unwrap();
        assert!(site.writes.borrow().is_empty());
        let outcome = submit(&site, Draft::new(0, action))
            .await
            .map_err(ReservationError::from);
        if after == TICKET {
            assert!(matches!(outcome, Ok(ReservationOutcome::Booked(t)) if t.seat=="001"));
        } else {
            assert_eq!(outcome, Err(ReservationError::OutcomeUnknown));
        }
        assert_eq!(site.writes.borrow().len(), 1);
    }
}

#[test]
fn mutation_registry_allows_only_exact_library_paths() {
    for path in [SEAT, MY, "/updateseat/"] {
        assert_eq!(mutation_url(path), Some(format!("{BASE}{path}").as_str()));
    }
    for path in [
        "/qspace",
        "/my/?cancel=1",
        "/seat/my/",
        "https://example.com",
    ] {
        assert!(mutation_url(path).is_none());
    }
}

const MOBILE: &str = r#"<div class="well"><h3><hr>西区&nbsp;001</h3>
<div class="cta-button"><h3>待入馆</h3>
<a onclick="eval(vpn_rewrite_js((function(){return showConfirmModal ('到馆?', 'ruguan1', 42);}).toString()));">线上签到</a>
<a href="?cancel=1&amp;ri=42">取消预约</a></div></div>"#;

#[tokio::test]
async fn mobile_controls_support_checkin_and_cancel_with_readback() {
    let ticket = parse_current(MOBILE).unwrap().unwrap().summary();
    assert_eq!(ticket["actions"], json!(["cancel", "checkin"]));
    assert_eq!(ticket["unrecognizedAction"], false);
    for (action, param, after, result) in [
        ("prepareCancel", "cancel", EMPTY, "cancelled"),
        (
            "prepareCheckin",
            "firstruguan",
            r#"<div class="well"><h3><hr>西区&nbsp;001</h3><div class="cta-button"><h3>已入馆</h3></div></div>"#,
            "refreshed",
        ),
    ] {
        let site = fake(&[MOBILE, MOBILE, after]);
        let mut state = State::default();
        state.call(&site, &json!({"action":action})).await.unwrap();
        assert_eq!(
            state.call(&site, &confirm()).await.unwrap()["result"],
            result
        );
        assert_eq!(*site.writes.borrow(), [format!("/my/?{param}=1&ri=42")]);
    }
}

#[test]
fn mobile_controls_reject_ambiguous_links_and_mixed_reservations() {
    for bad in [
        "https://example.org/my/?cancel=1&ri=42",
        "/seat/?cancel=1&ri=42",
        "?cancel=1&ri=42&ri=42",
        "?cancel=1&ri=42&midleave=1",
        "?cancel=1&ri=invalid",
        "javascript:showConfirmModal('确认','cancel',42);extra()",
    ] {
        let raw = MOBILE.replace("?cancel=1&amp;ri=42", bad);
        let ticket = parse_current(&raw).unwrap().unwrap().summary();
        assert_eq!(ticket["canCancel"], false);
        assert_eq!(ticket["unrecognizedAction"], true);
    }
    assert!(matches!(
        parse_current(&MOBILE.replace("ri=42", "ri=43")),
        Err("LibraryUnknown")
    ));
}

fn webvpn_active_card() -> String {
    let gateway = crate::webvpn::address(
        AccessMode::WebVpn,
        &url::Url::parse(&format!("{BASE}/updateseat")).unwrap(),
    )
    .unwrap();
    let button = |op: &str| {
        format!(
            r##"<a href="#" onclick="var vpn_return;eval(vpn_rewrite_js((function () {{ showConfirmModal('合成提示?', '{op}', '123'); }}).toString().slice(14, -2), 2));return vpn_return;">操作</a>"##
        )
    };
    format!(
        r#"<div class="well"><h3><hr>西区&nbsp;001</h3><a href="{}">我想换座</a><div class="cta-button"><h3>待入馆</h3>{}{}</div></div>"#,
        gateway.path(),
        button("cancel"),
        button("ruguan1")
    )
}

#[test]
fn webvpn_return_wrapper_and_relative_change_link_are_recognized_together() {
    let page = webvpn_active_card();
    let read = |html: &str| parse_current(html).unwrap().unwrap().summary();
    let ticket = read(&page);
    assert_eq!(ticket["canChange"], true);
    assert_eq!(ticket["unrecognizedAction"], false);
    assert_eq!(ticket["actions"], json!(["cancel", "checkin"]));
    for bad in [
        page.replace("14, -2", "12, -1"),
        page.replace("); }", "); extra(); }"),
        page.replace("return vpn_return", "return other"),
    ] {
        assert_eq!(read(&bad)["actions"], json!([]));
        assert_eq!(read(&bad)["unrecognizedAction"], true);
    }
}

#[tokio::test]
async fn webvpn_book_then_manage_uses_fresh_draft_and_one_write_per_step() {
    let page = webvpn_active_card();
    let checked = page.replace("待入馆", "已入馆").replace("ruguan1", "leave");
    for (action, param, after, result) in [
        (
            "prepareCheckin",
            "firstruguan",
            checked.as_str(),
            "refreshed",
        ),
        ("prepareCancel", "cancel", EMPTY, "cancelled"),
    ] {
        let site = Fake {
            reads: RefCell::new(VecDeque::from([
                AREAS, FREE, EMPTY, AREAS, FREE, EMPTY, &page, &page, &page, after,
            ])),
            writes: RefCell::default(),
            notice: None,
        };
        let mut s = State::default();
        s.call(&site, &prepare()).await.unwrap();
        let booked = s.call(&site, &confirm()).await.unwrap();
        assert_eq!(booked["result"], "booked");
        assert_eq!(booked["ticket"]["actions"], json!(["cancel", "checkin"]));
        assert_eq!(booked["ticket"]["unrecognizedAction"], false);
        let draft = s.call(&site, &json!({"action":action})).await.unwrap();
        assert_eq!(draft["seat"], booked["ticket"]["seat"]);
        let submit = json!({"action":"confirm","confirmed":true,"token":draft["token"]});
        assert_eq!(s.call(&site, &submit).await.unwrap()["result"], result);
        assert_eq!(s.call(&site, &submit).await, Err("LibraryExpired"));
        assert_eq!(site.writes.borrow().len(), 2);
        assert_eq!(site.writes.borrow()[1], format!("/my/?{param}=1&ri=123"));
    }
}
