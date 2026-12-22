use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

const EMPTY: &str = "<div>暂无预约</div>";
const TICKET: &str = r#"<div class="well"><h3><hr>西区&nbsp;001</h3><div class="cta-button"><h3>待入馆</h3><button onclick="showConfirmModal('确认','cancel','1234')"></button></div></div><div class="notwell"><button onclick="showConfirmModal('确认','cancel','6789')"></button></div>"#;
const AREAS: &str = r#"{"sp":{"west":"西区"}}"#;
const FREE: &str = r#"{"seat":{"001":0,"002":1}}"#;
const BUSY: &str = r#"{"seat":{"001":1}}"#;
struct Fake<'a> {
    reads: RefCell<VecDeque<&'a str>>,
    writes: RefCell<Vec<String>>,
}
fn fake(replies: &[&'static str]) -> Fake<'static> {
    Fake {
        reads: RefCell::new(replies.iter().copied().collect()),
        writes: RefCell::default(),
    }
}
impl Site for Fake<'_> {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String> {
        match path {
            MY => assert!(params.is_empty()),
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
    async fn send_once(&self, path: &str, params: &[(&str, &str)]) {
        self.writes.borrow_mut().push(format!(
            "{}?{}",
            path,
            params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&")
        ));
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
    assert_eq!(t.cancel.as_deref(), Some("1234"));
    assert_eq!(t.seat, "001");
    assert_eq!(t.area, "西区");
    assert_eq!(t.status, "待入馆");
    assert!(!t.summary().to_string().contains("1234"));
    assert_eq!(
        parse_current(&TICKET.replace("'cancel'", "'leave'"))
            .unwrap()
            .unwrap()
            .cancel,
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
