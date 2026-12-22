//! Immediate reservations. The school uses GET for mutations. Never route
//! these through cached campus reads or an auto-login/replay client.
mod login;
use super::{Error, Services, Sites};
use crate::{AccessMode, Requester, routing::Choice};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

type Result<T> = std::result::Result<T, &'static str>;
const BASE: &str = "http://rg.lib.xjtu.edu.cn:8086";
const MY: &str = "/my/";
const SEAT: &str = "/seat/";

pub struct Library<'a>(&'a Services);

impl<'a> Sites<'a> {
    pub fn library(&self) -> Library<'a> {
        Library(self.0)
    }
}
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
    cancel: Option<String>,
    status: String,
}
impl Ticket {
    fn summary(&self) -> Value {
        json!({"area":self.area,"seat":self.seat,"canCancel":self.cancel.is_some(),"state":self.status})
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
    let line = card
        .select(&Selector::parse("hr").unwrap())
        .next()?
        .next_sibling()?;
    let (area, seat) = line.value().as_text()?.trim().rsplit_once('\u{a0}')?;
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
    let status = sel(".cta-button h3:not([class])");
    let mut count = 0;
    for card in doc.select(&cards) {
        let mut statuses = card.select(&status);
        let Some(state) = statuses.next() else {
            return false;
        };
        if statuses.next().is_some()
            || !matches!(
                state.text().collect::<String>().trim(),
                "超时未入馆" | "已取消" | "已取消预约" | "正常离馆" | "已离馆" | "已结束"
            )
            || !card
                .select(&title)
                .any(|el| el.text().any(|s| s.contains("预约座位")))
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
        return if empty || completed_history(&doc) {
            Ok(None)
        } else {
            Err("LibraryUnknown")
        };
    };
    if active.next().is_some() {
        return Err("LibraryUnknown");
    }
    let (area, seat) = seat_line(card).ok_or("LibraryUnknown")?;
    static ACTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*showConfirmModal\(\s*'[^']*'\s*,\s*'cancel'\s*,\s*'([0-9]{1,20})'\s*\)\s*;?\s*$"#).unwrap()
    });
    let mut cancel = None;
    for button in card.select(&sel("[onclick]:not([disabled])")) {
        if let Some(c) = button.attr("onclick").and_then(|s| ACTION.captures(s)) {
            if cancel.as_deref().is_some_and(|id| id != &c[1]) {
                return Err("LibraryUnknown");
            }
            cancel = Some(c[1].to_owned());
        }
    }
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
        cancel,
    }))
}

trait Site {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String>;
    async fn send_once(&self, path: &str, params: &[(&str, &str)]);
}
struct Live<'a> {
    services: &'a Services,
    bound: std::sync::OnceLock<(AccessMode, Requester)>,
}
impl<'a> Live<'a> {
    fn new(services: &'a Services) -> Self {
        Self {
            services,
            bound: Default::default(),
        }
    }
    async fn read_only(&self, path: &str, params: &[(&str, &str)]) -> super::Result<String> {
        let ctx = &self.services.ctx;
        let mut choice = match self.bound.get() {
            Some((mode, _)) => Choice::fixed(*mode),
            None => {
                self.services
                    .policy
                    .start(ctx, &url::Url::parse(BASE).unwrap())
                    .await
            }
        };
        let mut first = self.get(&mut choice, path, params).await;
        if first.is_err() && choice.fallback() {
            first = self.get(&mut choice, path, params).await;
        }
        if matches!(&first, Err(crate::Error::Http(_,status)) if matches!(status.as_u16(),301..=303|307|308|401))
        {
            login::resume(ctx, choice.mode)
                .await
                .map_err(|_| Error::Authorization("图书馆"))?;
            return Ok(self.get(&mut choice, path, params).await?);
        }
        Ok(first?)
    }
    async fn get(
        &self,
        choice: &mut Choice,
        path: &str,
        params: &[(&str, &str)],
    ) -> crate::Result<String> {
        let ctx = &self.services.ctx;
        let mode = choice.mode;
        let client = if let Some((_, client)) = self.bound.get() {
            client.clone()
        } else {
            let route = ctx.route(mode);
            crate::auth::prepare(ctx, &route, mode, None).await?;
            self.services.client().bind(mode, &route)
        };
        let mut req = client
            .get(format!("{BASE}{path}"))
            .header("Referer", format!("{BASE}{SEAT}"))
            .header("Cache-Control", "no-store");
        if !params.is_empty() {
            req = req.query(params);
        }
        if path != MY {
            req = req
                .header("X-Requested-With", "XMLHttpRequest")
                .header("Accept", "application/json, text/javascript, */*; q=0.01");
        }
        let response = req.send_on(choice).await?;
        self.bound.get_or_init(|| (mode, client));
        if response.status().as_u16() != 200 {
            return Err(crate::Error::Http("图书馆", response.status()));
        }
        response.text().await.map_err(|_| crate::Error::Transport)
    }
}
impl Site for Live<'_> {
    async fn read(&self, path: &str, params: &[(&str, &str)]) -> Result<String> {
        self.read_only(path, params).await.map_err(|e| match e {
            Error::Authorization(_) => "LibraryLogin",
            Error::Request(crate::Error::Http(_, status)) => match status.as_u16() {
                301..=303 | 307 | 308 | 401 => "LibraryLogin",
                403 => "LibraryDenied",
                _ => "Unavailable",
            },
            _ => "Unavailable",
        })
    }
    async fn send_once(&self, path: &str, params: &[(&str, &str)]) {
        // No redirect following. Even a transport failure can mean a committed
        // mutation. Only the subsequent GET /my/ can establish current state.
        let Some((_, client)) = self.bound.get() else {
            return;
        };
        let _ = client
            .get(format!("{BASE}{path}"))
            .header("Referer", format!("{BASE}{SEAT}"))
            .header("Cache-Control", "no-store")
            .query(params)
            .send()
            .await;
    }
}

async fn current(site: &impl Site) -> Result<Option<Ticket>> {
    parse_current(&site.read(MY, &[]).await?)
}

#[derive(Debug)]
struct Area {
    floor: String,
    id: String,
}
impl Area {
    fn parse(p: &Value) -> Result<Self> {
        let floor = p["floor"].as_str().ok_or("Rejected")?;
        if !floor_allowed(floor) {
            return Err("Rejected");
        }
        Ok(Self {
            floor: floor.into(),
            id: p["area"]
                .as_str()
                .filter(|s| area_code(s))
                .ok_or("Rejected")?
                .into(),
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
    async fn check(&self, site: &impl Site, seat: &str) -> Result<String> {
        let (name, free) = self.load(site).await?;
        if !free.iter().any(|s| s == seat) {
            return Err("LibraryTaken");
        }
        if current(site).await?.is_some() {
            return Err("LibraryExisting");
        }
        Ok(name)
    }
}

enum Action {
    Book(Area, String, String),
    Cancel(Ticket),
}
struct Draft {
    token: u64,
    expires: Instant,
    action: Action,
}
#[derive(Default)]
struct State {
    serial: u64,
    draft: Option<Draft>,
}
/// 绑定账号的即时预约。写入前需显式确认，一次性令牌仅在本实例有效。
pub struct ReservationDesk {
    services: Services,
    state: Mutex<State>,
}
impl ReservationDesk {
    /// current 和 snapshot 仅读取。prepare 或 prepareCancel 创建 60 秒草稿，
    /// 仅 confirm 携带 token 和 confirmed=true 会提交一次并回读结果。
    pub async fn handle(&self, p: &Value) -> Value {
        let result = async {
            let mut state = self.state.try_lock().map_err(|_| "LibraryBusy")?;
            let site = Live::new(&self.services);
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
            Some("prepare") => {
                self.draft = None;
                let area = Area::parse(p)?;
                let seat = p["seat"].as_str().filter(|s| valid(s)).ok_or("Rejected")?;
                let name = area.check(site, seat).await?;
                Action::Book(area, name, seat.into())
            }
            Some("prepareCancel") => {
                self.draft = None;
                let ticket = current(site)
                    .await?
                    .filter(|t| t.cancel.is_some())
                    .ok_or("LibraryNoCancel")?;
                Action::Cancel(ticket)
            }
            Some("confirm") => {
                let draft = self.draft.take().ok_or("LibraryExpired")?;
                if p["confirmed"] != true
                    || p["token"].as_u64() != Some(draft.token)
                    || Instant::now() >= draft.expires
                {
                    return Err("LibraryExpired");
                }
                return submit(site, draft).await;
            }
            _ => return Err("Rejected"),
        };
        self.serial += 1;
        let mut data = match &action {
            Action::Book(_, name, seat) => json!({"area":name,"seat":seat,"cancel":false}),
            Action::Cancel(t) => json!({"area":t.area,"seat":t.seat,"cancel":true}),
        };
        data["token"] = json!(self.serial);
        self.draft = Some(Draft {
            token: self.serial,
            expires: Instant::now() + Duration::from_secs(60),
            action,
        });
        Ok(data)
    }
}

async fn submit(site: &impl Site, draft: Draft) -> Result<Value> {
    let (path, params) = match &draft.action {
        Action::Book(area, name, seat) => {
            if area.check(site, seat).await? != *name {
                return Err("LibraryArea");
            }
            (SEAT, [("kid", seat.as_str()), ("sp", area.id.as_str())])
        }
        Action::Cancel(ticket) => {
            if current(site).await?.as_ref() != Some(ticket) {
                return Err("LibraryChanged");
            }
            (
                MY,
                [
                    ("cancel", "1"),
                    ("ri", ticket.cancel.as_deref().ok_or("LibraryNoCancel")?),
                ],
            )
        }
    };
    if Instant::now() >= draft.expires {
        return Err("LibraryExpired");
    }
    site.send_once(path, &params).await;
    let after = current(site).await.map_err(|_| "LibraryUnknown")?;
    match (&draft.action, &after) {
        (Action::Book(_, name, seat), Some(t)) if name == &t.area && seat == &t.seat => {
            Ok(json!({"ticket":t.summary(),"result":"booked"}))
        }
        (Action::Cancel(_), None) => Ok(json!({"result":"cancelled"})),
        _ => Err("LibraryUnknown"),
    }
}

#[cfg(test)]
mod tests;
