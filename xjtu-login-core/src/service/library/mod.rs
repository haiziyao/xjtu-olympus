//! Immediate reservations. The school uses GET for mutations. Never route
//! these through cached campus reads or an auto-login/replay client.
mod api;
mod controls;
pub use api::*;
pub use controls::Operation as ReservationAction;
mod login;
mod notice;
use super::{Error, Services, registry};
use crate::{AccessMode, Requester, routing::Choice};
use controls::{Controls, Operation};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

type Result<T> = std::result::Result<T, &'static str>;
const BASE: &str = "http://rg.lib.xjtu.edu.cn:8086";
const MY: &str = "/my/";
const SEAT: &str = "/seat/";

pub struct Library<'a>(&'a Services);

fn floor_allowed(floor: &str) -> bool {
    matches!(
        floor,
        "xingqing2floor"
            | "xingqing3floor"
            | "xingqing4floor"
            | "inno1floor"
            | "inno2floor"
            | "yanta1floor"
            | "yanta2floor"
            | "yanta3floor"
            | "yanta4floor"
    )
}
fn area_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
impl Library<'_> {
    /// 当前楼层的分区编号和名称。
    pub async fn areas(&self, floor: &str) -> super::Result<Value> {
        if !floor_allowed(floor) {
            return Err(Error::Input("楼层"));
        }
        let site = Live::new(self.0);
        let raw = site
            .read_only("/qspace", &[("lang", "zh"), ("floor", floor)])
            .await?;
        parse_areas(&raw)
    }
    /// 当前快照，不代表未来时段可预约。
    pub async fn free_seats(&self, area: &str) -> super::Result<Vec<String>> {
        if !area_code(area) {
            return Err(Error::Input("图书馆区域"));
        }
        let site = Live::new(self.0);
        let raw = site.read_only("/qseat", &[("sp", area)]).await?;
        parse_seats(&raw)
    }
    /// 每个账号会话保留一个实例，以便跨请求确认同一份草稿。
    pub fn reservations(&self) -> ReservationDesk {
        ReservationDesk {
            services: self.0.clone(),
            generation: Arc::downgrade(&self.0.ctx.route(AccessMode::WebVpn)),
            state: Mutex::default(),
        }
    }
}
fn parse_areas(raw: &str) -> super::Result<Value> {
    let reply: Value = serde_json::from_str(raw).map_err(|_| Error::Schema("楼层区域"))?;
    let map = reply["sp"].as_object().ok_or(Error::Schema("楼层区域"))?;
    Ok(Value::Array(
        map.iter()
            .filter_map(|(id, name)| {
                let name = name.as_str()?.trim();
                (area_code(id) && !name.is_empty() && name.len() <= 240)
                    .then(|| json!({"id":id,"name":name}))
            })
            .collect(),
    ))
}
fn parse_seats(raw: &str) -> super::Result<Vec<String>> {
    let seats: Value = serde_json::from_str(raw).map_err(|_| Error::Schema("座位"))?;
    let map = seats["seat"].as_object().ok_or(Error::Schema("座位"))?;
    if map.values().any(|s| !s.is_i64()) {
        return Err(Error::Schema("座位状态"));
    }
    Ok(map
        .iter()
        .filter(|(k, v)| valid(k) && **v == 0)
        .map(|(k, _)| k.clone())
        .collect())
}

#[derive(Debug, Clone, PartialEq)]
struct Ticket {
    area: String,
    seat: String,
    controls: Controls,
    status: String,
}
impl Ticket {
    fn summary(&self) -> Value {
        Reservation::from(self).summary()
    }
}

fn valid(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 32
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && code.bytes().any(|b| b.is_ascii_digit())
}

fn seat_line(card: scraper::ElementRef<'_>) -> Option<(String, String)> {
    // WebVPN can insert comments and inline elements between the rule and the seat.
    // Never borrow text from another line or from a control.
    let rule = card.select(&Selector::parse("hr").unwrap()).next()?;
    let mut text = String::new();
    for node in rule.next_siblings() {
        if let Some(t) = node.value().as_text() {
            text.push_str(t);
        } else if let Some(el) = scraper::ElementRef::wrap(node) {
            if !matches!(el.value().name(), "span" | "b" | "strong" | "em") {
                break;
            }
            text.extend(el.text());
        }
    }
    let (area, seat) = text.trim().rsplit_once(char::is_whitespace)?;
    let (area, seat) = (area.trim(), seat.trim());
    if area.is_empty() || area.len() > 240 || !valid(seat) {
        return None;
    }
    Some((area.to_owned(), seat.to_owned()))
}

// Some /my/ responses contain only completed records and no empty-state label.
// Absence of a current card, or a bare .notwell class, is insufficient.
fn completed_history(doc: &Html) -> bool {
    let sel = |s: &str| Selector::parse(s).expect("static selector");
    if doc
        .select(&sel(
            ".well, [onclick*=showConfirmModal], a[href*='?cancel=']",
        ))
        .next()
        .is_some()
    {
        return false;
    }
    let cards = sel("div.notwell");
    let title = sel(".cta-contents .cta-title");
    let status = sel(".cta-button h3");
    let mut count = 0;
    for card in doc.select(&cards) {
        let mut statuses = card.select(&status);
        let Some(state) = statuses.next() else {
            return false;
        };
        // The school also renders the details link as an h3 after the status.
        // Only accept this exact secondary heading. Conflicting states stay unknown.
        if let Some(details) = statuses.next()
            && (details.text().collect::<String>().trim() != "查看详情信息"
                || statuses.next().is_some())
        {
            return false;
        }
        if !matches!(
            state
                .text()
                .collect::<String>()
                .trim()
                .trim_end_matches(['。', '！', '!']),
            "超时未入馆"
                | "已取消"
                | "已取消预约"
                | "正常离馆"
                | "已离馆"
                | "已结束"
                | "已违约"
                | "已失效"
                | "超时取消"
                | "已签退"
                | "已退座"
        ) || !card
            .select(&title)
            .any(|el| el.text().collect::<String>().contains("预约座位"))
            || seat_line(card).is_none()
        {
            return false;
        }
        count += 1;
    }
    // Reject orphaned or newly named cards mixed into an otherwise valid page.
    count > 0
        && doc.select(&sel(".cta-button")).count() == count
        && doc.select(&sel(".cta-contents")).count() == count
}

fn parse_current(page: &str) -> Result<Option<Ticket>> {
    let doc = Html::parse_document(page);
    let sel = |s: &str| Selector::parse(s).expect("static selector");
    if doc.select(&sel("input[type=password]")).next().is_some() {
        return Err("LibraryLogin");
    }
    let cards = sel("div.well");
    let mut active = doc.select(&cards);
    let Some(card) = active.next() else {
        // The live /my/ page uses 入馆申请 for seat reservations. Match
        // the complete message, not a fragment of a help or error page.
        let empty = doc
            .select(&sel("p, div, h3, h4, span, center, body"))
            .any(|el| {
                let text = el.text().collect::<String>();
                matches!(
                    text.trim().trim_end_matches(['。', '！', '!']),
                    "暂无预约"
                        | "没有预约"
                        | "无预约"
                        | "当前暂无预约"
                        | "暂无预约记录"
                        | "暂无入馆申请"
                )
            });
        let has_records = doc.select(&sel(".notwell, .cta-contents, .cta-button, [onclick*=showConfirmModal], a[href*='?cancel=']")).next().is_some();
        return if (empty && !has_records) || completed_history(&doc) {
            Ok(None)
        } else {
            Err("LibraryUnknown")
        };
    };
    if active.next().is_some() {
        return Err("LibraryUnknown");
    }
    let (area, seat) = seat_line(card).ok_or("LibraryUnknown")?;
    let controls = controls::parse(card)?;
    let status = card
        .select(&sel(".cta-button h3:not([class])"))
        .next()
        .map(|e| {
            e.text()
                .collect::<String>()
                .trim()
                .chars()
                .take(50)
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(Ticket {
        area,
        seat,
        status,
        controls,
    }))
}

trait Site {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String>;
    async fn send_once(&self, path: &str, params: &[(&str, &str)]) -> Option<String>;
}
// WebVPN can return the sign-in form with a successful HTTP status.
// Only the fixed, read-only endpoints may re-establish a session.
fn login_body(path: &str, body: &str) -> bool {
    if !matches!(path, MY | "/seat/my/" | "/seat/my" | "/qseat" | "/qspace")
        || !body
            .trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n'])
            .starts_with('<')
    {
        return false;
    }
    let doc = Html::parse_document(body);
    doc.select(&Selector::parse("form input[type=password],form[action^='/auth/login/']").unwrap())
        .next()
        .is_some()
}

struct Live<'a> {
    services: &'a Services,
    bound: std::sync::OnceLock<Requester>,
    generation: Weak<crate::session::RouteSession>,
}
impl<'a> Live<'a> {
    fn new(services: &'a Services) -> Self {
        Self {
            services,
            bound: Default::default(),
            generation: Arc::downgrade(&services.ctx.route(AccessMode::WebVpn)),
        }
    }
    async fn read_only(&self, path: &str, params: &[(&str, &str)]) -> super::Result<String> {
        let ctx = &self.services.ctx;
        // The logical origin speaks HTTP. Never send credentials to it directly,
        // even when a cached route is available or a caller forces Direct.
        if self.services.policy == crate::AccessPolicy::Direct {
            return Err(Error::UnsupportedRoute);
        }
        let mut choice = Choice::fixed(AccessMode::WebVpn);
        let first = self.get(&mut choice, path, params).await;
        if matches!(&first, Err(Error::Request(crate::Error::Http(_,status))) if matches!(status.as_u16(),301..=303|307|308|401))
            || matches!(&first,Ok(body) if login_body(path,body))
        {
            login::resume(ctx, &self.generation)
                .await
                .map_err(|_| Error::Authorization("图书馆"))?;
            let refreshed = self.get(&mut choice, path, params).await?;
            if login_body(path, &refreshed) {
                return Err(Error::Authorization("图书馆"));
            }
            return Ok(refreshed);
        }
        first
    }
    async fn get(
        &self,
        choice: &mut Choice,
        path: &str,
        params: &[(&str, &str)],
    ) -> super::Result<String> {
        let ctx = &self.services.ctx;
        let endpoint = match path {
            "/qspace" => registry::read_url(61, registry::Auth::Library)?,
            "/qseat" => registry::read_url(62, registry::Auth::Library)?,
            MY if params.is_empty() => mutation_url(MY).ok_or(Error::UnsupportedRoute)?,
            "/seat/my/" if params.is_empty() => "http://rg.lib.xjtu.edu.cn:8086/seat/my/",
            "/seat/my" if params.is_empty() => "http://rg.lib.xjtu.edu.cn:8086/seat/my",
            _ => return Err(Error::UnsupportedRoute),
        };
        let mode = choice.mode;
        let client = if let Some(client) = self.bound.get() {
            client.clone()
        } else {
            let route = ctx.route(mode);
            if !self.generation.ptr_eq(&Arc::downgrade(&route)) {
                return Err(crate::Error::SessionExpired.into());
            }
            crate::auth::prepare(ctx, &route, mode, None).await?;
            self.services.client().bind(mode, &route)
        };
        let mut req = client
            .get(endpoint)
            .header("Referer", format!("{BASE}{SEAT}"))
            .header("Cache-Control", "no-store");
        if !params.is_empty() {
            req = req.query(params);
        }
        if !matches!(path, MY | "/seat/my/" | "/seat/my") {
            req = req
                .header("X-Requested-With", "XMLHttpRequest")
                .header("Accept", "application/json, text/javascript, */*; q=0.01");
        }
        let response = req.send_on(choice).await?;
        self.bound.get_or_init(|| client);
        if response.status().as_u16() != 200 {
            return Err(crate::Error::Http("图书馆", response.status()).into());
        }
        response
            .text()
            .await
            .map_err(|_| crate::Error::Transport.into())
    }
}
// The only GET mutation targets. The same /my/ path without a query is a
// read, but the operation as registered must never authorize automatic replay.
fn mutation_url(path: &str) -> Option<&'static str> {
    let id = match path {
        SEAT => 103,
        "/updateseat/" => 104,
        MY => 105,
        _ => return None,
    };
    let op = registry::operation(id);
    (op.route == registry::Route::WebVpn
        && op.auth == registry::Auth::Library
        && op.effect == registry::Effect::Write
        && op.method == reqwest::Method::GET
        && op.url.strip_prefix(BASE) == Some(path))
    .then_some(op.url)
}

impl Site for Live<'_> {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String> {
        self.read_only(path, params).await.map_err(|e| match e {
            Error::Authorization(_) => "LibraryLogin",
            Error::UnsupportedRoute => "UnsupportedRoute",
            Error::Request(crate::Error::Http(_, status)) => match status.as_u16() {
                301..=303 | 307 | 308 | 401 => "LibraryLogin",
                403 => "LibraryDenied",
                _ => "Unavailable",
            },
            _ => "Unavailable",
        })
    }
    async fn send_once(&self, path: &str, params: &[(&str, &str)]) -> Option<String> {
        // No redirect following. Even a transport failure can mean a committed
        // mutation. Only the subsequent GET /my/ can establish current state.
        let client = self.bound.get()?;
        let response = client
            .get(mutation_url(path)?)
            .header("Referer", format!("{BASE}{SEAT}"))
            .header("Cache-Control", "no-store")
            .query(params)
            .send_once()
            .await
            .ok()?;
        notice::read(response).await
    }
}

async fn current(site: &impl Site) -> Result<Option<Ticket>> {
    read_record(site, None).await
}

async fn read_record(
    site: &impl Site,
    notice: Option<&mut Option<String>>,
) -> Result<Option<Ticket>> {
    // Try alternate read pages only when the primary route has no booking markup.
    // Never use a fallback to override a conflicting card or replay an action.
    for path in [MY, "/seat/my/", "/seat/my"] {
        let page = match site.read(path, &[]).await {
            Ok(page) => page,
            Err("Unavailable") if path != MY => continue,
            Err(code) => return Err(code),
        };
        match parse_current(&page) {
            Err("LibraryUnknown") => {
                let doc = Html::parse_document(&page);
                let records = Selector::parse(".well, .notwell, .cta-contents, .cta-button, [onclick*=showConfirmModal], a[href*='?cancel=']").unwrap();
                if doc.select(&records).next().is_some() {
                    return Err("LibraryRecordFormat");
                }
            }
            result => {
                if let Some(dest) = notice
                    && dest.is_none()
                    && path == MY
                    && result.is_ok()
                {
                    *dest = notice::flash(&page);
                }
                return result;
            }
        }
    }
    Err("LibraryRecordPage")
}

#[derive(Debug)]
struct Area {
    floor: String,
    id: String,
}
impl Area {
    fn parse(p: &Value) -> Result<Self> {
        Self::new(
            p["floor"].as_str().ok_or("Rejected")?,
            p["area"].as_str().ok_or("Rejected")?,
        )
    }
    fn new(floor: &str, id: &str) -> Result<Self> {
        if !floor_allowed(floor) || !area_code(id) {
            return Err("Rejected");
        }
        Ok(Self {
            floor: floor.into(),
            id: id.into(),
        })
    }
    async fn load(&self, site: &impl Site) -> Result<(String, Vec<String>)> {
        let names: Value = serde_json::from_str(
            &site
                .read("/qspace", &[("lang", "zh"), ("floor", &self.floor)])
                .await?,
        )
        .map_err(|_| "Parse")?;
        let name = names["sp"][&self.id]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 240)
            .ok_or("LibraryArea")?;
        let raw = site.read("/qseat", &[("sp", &self.id)]).await?;
        Ok((name.into(), parse_seats(&raw).map_err(|_| "Parse")?))
    }
    async fn check(
        &self,
        site: &impl Site,
        seat: &str,
        original: Option<&Ticket>,
    ) -> Result<String> {
        let (name, free) = self.load(site).await?;
        if !free.iter().any(|s| s == seat) {
            return Err("LibraryTaken");
        }
        if current(site).await?.as_ref() != original {
            return Err(if original.is_some() {
                "LibraryChanged"
            } else {
                "LibraryExisting"
            });
        }
        Ok(name)
    }
}

enum Action {
    Book(Area, String, String),
    Change(Area, String, String, Ticket),
    Manage(Operation, Ticket),
}
impl Action {
    async fn choose(site: &impl Site, area: Area, seat: &str, change: bool) -> Result<Self> {
        if !valid(seat) {
            return Err("Rejected");
        }
        if !change {
            let name = area.check(site, seat, None).await?;
            return Ok(Self::Book(area, name, seat.into()));
        }
        let old = current(site).await?.ok_or("LibraryChanged")?;
        if !old.controls.change {
            return Err("LibraryNoAction");
        }
        let name = area.check(site, seat, Some(&old)).await?;
        if name == old.area && seat == old.seat {
            return Err("LibraryExisting");
        }
        Ok(Self::Change(area, name, seat.into(), old))
    }

    async fn manage(site: &impl Site, op: Operation) -> Result<Self> {
        let absent = if op == Operation::Cancel {
            "LibraryNoCancel"
        } else {
            "LibraryNoAction"
        };
        let t = current(site).await?.ok_or(absent)?;
        if !t.controls.ids.contains_key(&op) {
            return Err(if t.controls.unreadable {
                "LibraryActionUnknown"
            } else {
                absent
            });
        }
        Ok(Self::Manage(op, t))
    }
}
struct Draft {
    token: u64,
    expires: Instant,
    action: Action,
}
impl Draft {
    fn new(token: u64, action: Action) -> Self {
        Self {
            token,
            expires: Instant::now() + Duration::from_secs(60),
            action,
        }
    }
}
#[derive(Default)]
struct State {
    serial: u64,
    draft: Option<Draft>,
}
/// 绑定账号的即时预约。写入前需显式确认，一次性令牌仅在本实例有效。
pub struct ReservationDesk {
    services: Services,
    generation: Weak<crate::session::RouteSession>,
    state: Mutex<State>,
}
impl ReservationDesk {
    /// current 和 snapshot 仅读取。prepare 或 prepareCancel 创建 60 秒草稿，
    /// 仅 confirm 携带 token 和 confirmed=true 会提交一次并回读结果。
    pub async fn handle(&self, p: &Value) -> Value {
        let result = async {
            let mut state = self.state.try_lock().map_err(|_| "LibraryBusy")?;
            let site = Live::new(&self.services);
            if !self.generation.ptr_eq(&site.generation) {
                state.draft = None;
                return Err("LibraryExpired");
            }
            state.call(&site, p).await
        }
        .await;
        match result {
            Ok(data) => json!({"status":"ok","data":data}),
            Err(code) => json!({"status":"error","code":code}),
        }
    }
}

impl State {
    async fn call(&mut self, site: &impl Site, p: &Value) -> Result<Value> {
        // This service has no verified future-slot contract.
        if ["date", "start", "end", "slot", "time"]
            .iter()
            .any(|k| p.get(k).is_some())
        {
            return Err("Rejected");
        }
        let action = match p["action"].as_str() {
            Some("current") => {
                return Ok(json!({"ticket":current(site).await?.map(|t|t.summary())}));
            }
            Some("snapshot") => {
                let (area, free) = Area::parse(p)?.load(site).await?;
                return Ok(json!({"area":area,"free":free}));
            }
            Some(kind @ ("prepare" | "prepareChange")) => {
                self.draft = None;
                let area = Area::parse(p)?;
                let seat = p["seat"].as_str().ok_or("Rejected")?;
                Action::choose(site, area, seat, kind == "prepareChange").await?
            }
            Some(
                kind @ ("prepareCancel" | "prepareCheckin" | "prepareLeave" | "prepareReturn"),
            ) => {
                self.draft = None;
                let op = match kind {
                    "prepareCancel" => Operation::Cancel,
                    "prepareCheckin" => Operation::Checkin,
                    "prepareLeave" => Operation::Leave,
                    _ => Operation::Return,
                };
                Action::manage(site, op).await?
            }
            Some("confirm") => {
                let draft = self.draft.take().ok_or("LibraryExpired")?;
                if p["confirmed"] != true
                    || p["token"].as_u64() != Some(draft.token)
                    || Instant::now() >= draft.expires
                {
                    return Err("LibraryExpired");
                }
                return submit(site, draft).await.map(ReservationOutcome::into_json);
            }
            _ => return Err("Rejected"),
        };
        self.serial += 1;
        let mut data = match &action {
            Action::Book(_, name, seat) => json!({"area":name,"seat":seat,"cancel":false}),
            Action::Manage(op, t) => {
                json!({"operation":op.key(),"area":t.area,"seat":t.seat,"cancel":*op==Operation::Cancel})
            }
            Action::Change(_, name, seat, t) => {
                json!({"operation":"change","from":t.summary(),"area":name,"seat":seat})
            }
        };
        data["token"] = json!(self.serial);
        self.draft = Some(Draft::new(self.serial, action));
        Ok(data)
    }
}

async fn submit(site: &impl Site, draft: Draft) -> Result<ReservationOutcome> {
    if Instant::now() >= draft.expires {
        return Err("LibraryExpired");
    }
    let (path, params) = match &draft.action {
        Action::Book(area, name, seat) => {
            if area.check(site, seat, None).await? != *name {
                return Err("LibraryArea");
            }
            (SEAT, [("kid", seat.as_str()), ("sp", area.id.as_str())])
        }
        Action::Change(area, name, seat, old) => {
            if area.check(site, seat, Some(old)).await? != *name {
                return Err("LibraryArea");
            }
            (
                "/updateseat/",
                [("kid", seat.as_str()), ("sp", area.id.as_str())],
            )
        }
        Action::Manage(op, ticket) => {
            if current(site).await?.as_ref() != Some(ticket) {
                return Err("LibraryChanged");
            }
            (
                MY,
                [
                    (op.param(), "1"),
                    (
                        "ri",
                        ticket
                            .controls
                            .ids
                            .get(op)
                            .ok_or("LibraryNoAction")?
                            .as_str(),
                    ),
                ],
            )
        }
    };
    if Instant::now() >= draft.expires {
        return Err("LibraryExpired");
    }
    let mut denial = site.send_once(path, &params).await;
    let after = read_record(site, Some(&mut denial))
        .await
        .map_err(|_| "LibraryUnknown")?;
    match (&draft.action, &after) {
        (Action::Book(_, name, seat), Some(t)) if name == &t.area && seat == &t.seat => {
            Ok(ReservationOutcome::Booked(t.into()))
        }
        (Action::Change(_, name, seat, _), Some(t)) if name == &t.area && seat == &t.seat => {
            Ok(ReservationOutcome::Changed(t.into()))
        }
        (Action::Manage(op, old), Some(t))
            if *op != Operation::Cancel
                && old.area == t.area
                && old.seat == t.seat
                && !t.controls.ids.contains_key(op)
                && !t.controls.unreadable
                && t.status != old.status
                && !t.status.is_empty() =>
        {
            Ok(ReservationOutcome::Updated(*op, t.into()))
        }
        (Action::Manage(Operation::Cancel, _), None) => Ok(ReservationOutcome::Cancelled),
        // A school notice is not proof of success. Only surface it when the
        // read-back confirms the previous state, never over a changed record.
        (Action::Book(..), None) => rejected(denial),
        (Action::Change(_, _, _, old) | Action::Manage(_, old), Some(now)) if old == now => {
            rejected(denial)
        }
        _ => Err("LibraryUnknown"),
    }
}

fn rejected(reason: Option<String>) -> Result<ReservationOutcome> {
    reason
        .map(ReservationOutcome::Rejected)
        .ok_or("LibraryUnknown")
}

#[cfg(test)]
mod tests;
