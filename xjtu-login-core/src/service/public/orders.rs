//! 个人场馆操作必须绑定 WebVPN。网关已登录不能证明场馆已登录，
//! 每次建立绑定时另行核对首页的 userno，订单与交易请求不跟随跳转。
use super::{Error, NaiveDate, Result, Services, Value, Venues, registry};
use crate::{
    AccessMode, AccessPolicy, AccountContext, Requester, auth,
    endpoints::WEBVPN,
    http::{body, origin_is},
    routing::Choice,
    service::{required, text},
};
use scraper::{Html, Selector};
use std::{
    future::IntoFuture,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

const VPN: AccessMode = AccessMode::WebVpn;
const BASE: &str = "http://202.117.17.144:8080";
const HOME: &str = "http://202.117.17.144:8080/web/index.html";
const ENTRY: &str = "https://org.xjtu.edu.cn/openplatform/oauth/authorize?responseType=code&scope=user_info&appId=1659&state=1&redirectUri=http%3A%2F%2F202.117.17.144%3A8080%2Fweb%2Fcas%2Foauth2url.html";
const CALLBACK: &str = "http://202.117.17.144:8080/web/cas/oauth2url.html";
const LABEL: &str = "场馆订单";

/// 只给固定 OAuth 入口增加经网关回到场馆首页的权限。
pub(crate) fn venue_redirect(mode: AccessMode, entry: &Url, url: &Url) -> bool {
    mode == VPN
        && entry.as_str() == ENTRY
        && origin_is(url, BASE)
        && url.fragment().is_none()
        && match url.path() {
            "/web/cas/oauth2url.html" => !url.query_pairs().any(|(k, _)| {
                matches!(
                    k.as_ref(),
                    "redirectUri" | "redirect_uri" | "url" | "service"
                )
            }),
            "/web/index.html" | "/web/" | "/" => url.query().is_none(),
            _ => false,
        }
}

fn redirect(next: &mut Url) -> crate::Result<()> {
    if origin_is(next, "http://org.xjtu.edu.cn") {
        next.set_scheme("https")
            .map_err(|_| crate::Error::UnsupportedRoute)?;
    }
    if origin_is(next, "https://org.xjtu.edu.cn")
        && (!next.path().starts_with("/openplatform/")
            || next.query_pairs().any(|(key, v)| {
                (key == "appId" && v != "1659") || (key == "redirectUri" && v != CALLBACK)
            }))
    {
        return Err(crate::Error::UnsupportedRoute);
    }
    Ok(())
}

fn account_matches(ctx: &AccountContext, html: &str) -> Result<bool> {
    let doc = Html::parse_document(html);
    let selector = Selector::parse("input[id=userno],input[name=userno]").unwrap();
    let mut found = false;
    for value in doc
        .select(&selector)
        .filter_map(|node| node.value().attr("value"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !ctx.has_student_number() || ctx.check_student_number(value).is_err() {
            return Err(Error::Identity);
        }
        found = true;
    }
    Ok(found)
}

fn via_gateway(resp: &reqwest::Response) -> Result<()> {
    if resp.extensions().get::<AccessMode>() != Some(&VPN) || !origin_is(resp.url(), WEBVPN) {
        return Err(Error::UnsupportedRoute);
    }
    Ok(())
}

async fn signed_in(ctx: &AccountContext, client: &Requester) -> Result<bool> {
    let response = client.get(HOME).send().await?;
    via_gateway(&response)?;
    if response.status().is_redirection() || response.status() == 401 {
        return Ok(false);
    }
    let bytes = body(response, LABEL, 2 * 1024 * 1024).await?;
    account_matches(ctx, &String::from_utf8_lossy(&bytes))
}

async fn connect(svc: &Services) -> Result<Requester> {
    if svc.policy == AccessPolicy::Direct {
        return Err(Error::UnsupportedRoute);
    }
    let ctx = &svc.ctx;
    let route = ctx.route(VPN);
    // userno 是场馆的学号字段。别名首次使用前由独立的学堂身份接口绑定，
    // 不从场馆首页初始化学号，也不使用显示名或门户编号兜底。
    let identity = (!ctx.has_student_number()).then_some(crate::Service::Lms);
    auth::prepare(ctx, &route, VPN, identity).await?;
    let _lock = route.cas.lock().await;
    if !Arc::ptr_eq(&route, &ctx.route(VPN)) {
        return Err(crate::Error::SessionExpired.into());
    }
    let client = ctx.requester().bind(VPN, &route);
    if signed_in(ctx, &client).await? {
        return Ok(client);
    }
    // org 首次授权可能停在中间页。只对这个中间页重复读取入口一次。
    for pass in 0..2 {
        let landing = auth::follow(
            &route.client,
            &route.client,
            ctx,
            &mut Choice::fixed(VPN),
            Url::parse(ENTRY).unwrap(),
            None,
            redirect,
        )
        .await?;
        match landing {
            auth::Landing::Page(url) if origin_is(&url, BASE) => break,
            auth::Landing::Page(url) if pass == 0 && origin_is(&url, "https://org.xjtu.edu.cn") => {
                continue;
            }
            _ => return Err(Error::Authorization(LABEL)),
        }
    }
    if !signed_in(ctx, &client).await? {
        return Err(Error::Authorization(LABEL));
    }
    Ok(client)
}

fn endpoint(n: u8, effect: registry::Effect) -> Result<&'static str> {
    let op = registry::operation(n);
    if op.route != registry::Route::WebVpn
        || op.auth != registry::Auth::Venue
        || op.effect != effect
        || op.method
            != if effect == registry::Effect::Read {
                reqwest::Method::GET
            } else {
                reqwest::Method::POST
            }
    {
        return Err(Error::UnsupportedRoute);
    }
    Ok(op.url)
}

/// 一条本人订单。保留原站状态和价格字符串，不推断支付状态或金额单位。
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
pub struct VenueOrder {
    pub id: String,
    pub status: i64,
    pub created: Option<String>,
    pub price: Option<String>,
    pub details: Vec<VenueOrderItem>,
}
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
pub struct VenueOrderItem {
    pub date: Option<String>,
    pub time: Option<String>,
    pub area: Option<String>,
    pub venue: Option<String>,
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn orders(value: &Value) -> Result<Vec<VenueOrder>> {
    value
        .as_array()
        .ok_or(Error::Schema(LABEL))?
        .iter()
        .map(|r| {
            let id = required(r, "orderid")?;
            if !valid_id(&id) {
                return Err(Error::Schema(LABEL));
            }
            let status = required(r, "status")?
                .parse()
                .map_err(|_| Error::Schema(LABEL))?;
            let details = match &r["orderdetail"] {
                Value::Null => vec![],
                Value::Array(items) => items
                    .iter()
                    .map(|v| VenueOrderItem {
                        date: text(&v["stock"]["s_date"]),
                        time: text(&v["stock"]["time_no"]),
                        area: text(&v["stockdetail"]["sname"]),
                        venue: text(&v["service"]["name"]),
                    })
                    .collect(),
                _ => return Err(Error::Schema(LABEL)),
            };
            Ok(VenueOrder {
                id,
                status,
                created: text(&r["createdate"]),
                price: text(&r["price"]),
                details,
            })
        })
        .collect()
}

async fn fetch(client: &Requester, page: u32) -> Result<Vec<VenueOrder>> {
    let url = endpoint(66, registry::Effect::Read)?;
    let response = client
        .get(url)
        .header("Referer", HOME)
        .query(&[
            ("page", page.to_string().as_str()),
            ("rows", "20"),
            ("status", ""),
            ("iscomment", ""),
            ("stockSDate", ""),
            ("stockEDate", ""),
        ])
        .send()
        .await?;
    via_gateway(&response)?;
    if response.status().is_redirection() || matches!(response.status().as_u16(), 401 | 403) {
        return Err(Error::Authorization(LABEL));
    }
    let bytes = body(response, LABEL, 4 * 1024 * 1024).await?;
    orders(&serde_json::from_slice(&bytes).map_err(|_| Error::Schema(LABEL))?)
}

#[must_use]
pub struct VenueOrders<'a> {
    svc: &'a Services,
    page: u32,
}
impl VenueOrders<'_> {
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }
}
impl<'a> IntoFuture for VenueOrders<'a> {
    type Output = Result<Vec<VenueOrder>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.page == 0 {
                return Err(Error::Input("场馆订单页码"));
            }
            let client = connect(self.svc).await?;
            fetch(&client, self.page).await
        })
    }
}
impl<'a> Venues<'a> {
    /// 本人场馆订单，默认第 1 页，每页最多 20 条。与体育平台订单分开。
    pub fn orders(&self) -> VenueOrders<'a> {
        VenueOrders {
            svc: self.0,
            page: 1,
        }
    }
}

/// 通过网关复查得到的场地快照。金额保留原始精度与单位。
#[derive(Clone, PartialEq, Eq)]
pub struct BookingSlot {
    pub stock_id: u64,
    pub area: String,
    pub time: String,
    pub price: String,
}

#[derive(PartialEq, Eq)]
pub enum VenuePreview {
    Book {
        project: u64,
        date: NaiveDate,
        slots: Vec<BookingSlot>,
    },
    Cancel(VenueOrder),
}

#[must_use = "核对 preview 后显式确认。丢弃草稿不会下单或取消。"]
pub struct VenueDraft {
    client: Requester,
    ctx: AccountContext,
    created: Instant,
    preview: VenuePreview,
}

pub enum VenueReceipt {
    Booked { order_id: String },
    Cancelled { order_id: String },
    CaptchaRequired,
}

fn selection(project: u64, ids: &[u64]) -> Result<()> {
    if project == 0
        || !(1..=8).contains(&ids.len())
        || ids
            .iter()
            .enumerate()
            .any(|(i, &id)| id == 0 || ids[..i].contains(&id))
    {
        return Err(Error::Input("场馆或时段编号"));
    }
    Ok(())
}

fn inventory(value: &Value, date: NaiveDate, ids: &[u64]) -> Result<Vec<BookingSlot>> {
    let rows = value["object"]
        .as_array()
        .ok_or(Error::Schema("场馆库存"))?;
    ids.iter()
        .map(|&stock_id| {
            let mut matching = rows.iter().filter(|row| {
                text(&row["stockid"]).and_then(|id| id.parse::<u64>().ok()) == Some(stock_id)
            });
            let row = matching.next().ok_or(Error::DraftExpired(LABEL))?;
            let stock = &row["stock"];
            if matching.next().is_some()
                || required(row, "status")? != "1"
                || required(stock, "s_date")? != date.to_string()
            {
                return Err(Error::DraftExpired(LABEL));
            }
            let price = required(stock, "price")?;
            let decimal = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            if !match price.split_once('.') {
                Some((whole, fraction)) => decimal(whole) && decimal(fraction),
                None => decimal(&price),
            } {
                return Err(Error::Schema("场馆时段价格"));
            }
            Ok(BookingSlot {
                stock_id,
                area: required(row, "sname")?,
                time: required(stock, "time_no")?,
                price,
            })
        })
        .collect()
}

// 明文的匿名场地展示数据不能作为交易依据。只在已认证的网关连接中复核这次选择。
async fn booking(
    client: &Requester,
    project: u64,
    date: NaiveDate,
    ids: &[u64],
) -> Result<VenuePreview> {
    // 与 OP-064 共享上游路径，但这里执行 OP-100 的交易前检查。
    // 独立核对交易的授权策略，不能借用匿名展示接口的通道或凭据。
    endpoint(100, registry::Effect::Write)?;
    let target = registry::url(64);
    if client.mode_for(target).await? != VPN {
        return Err(Error::UnsupportedRoute);
    }
    let response = client
        .get(target)
        .header("Referer", HOME)
        .query(&[
            ("serviceid", project.to_string()),
            ("s_date", date.to_string()),
        ])
        .send()
        .await?;
    via_gateway(&response)?;
    let bytes = body(response, LABEL, 4 * 1024 * 1024).await?;
    let value = serde_json::from_slice(&bytes).map_err(|_| Error::Schema("场馆库存"))?;
    let slots = inventory(&value, date, ids)?;
    Ok(VenuePreview::Book {
        project,
        date,
        slots,
    })
}

async fn cancellation(client: &Requester, id: &str) -> Result<VenuePreview> {
    for page in 1..=20 {
        let batch = fetch(client, page).await?;
        let done = batch.len() < 20;
        if let Some(order) = batch.into_iter().find(|o| o.id == id) {
            if !matches!(order.status, 0 | 1) {
                return Err(Error::DraftExpired(LABEL));
            }
            return Ok(VenuePreview::Cancel(order));
        }
        if done {
            break;
        }
    }
    Err(Error::Input("本人近期订单中没有该记录"))
}

impl Venues<'_> {
    /// 只准备下单，核对日期、价格、时段后再调用 confirm。
    pub async fn book(
        &self,
        project: u64,
        date: NaiveDate,
        stock_ids: &[u64],
    ) -> Result<VenueDraft> {
        selection(project, stock_ids)?;
        let client = connect(self.0).await?;
        let preview = booking(&client, project, date, stock_ids).await?;
        Ok(VenueDraft {
            client,
            ctx: self.0.ctx.clone(),
            created: Instant::now(),
            preview,
        })
    }
    /// 只准备取消。须在当前账号的订单列表中查到这个订单。
    pub async fn cancel(&self, order_id: &str) -> Result<VenueDraft> {
        if !valid_id(order_id) {
            return Err(Error::Input("场馆订单号"));
        }
        let client = connect(self.0).await?;
        let preview = cancellation(&client, order_id).await?;
        Ok(VenueDraft {
            client,
            ctx: self.0.ctx.clone(),
            created: Instant::now(),
            preview,
        })
    }
}

fn receipt(preview: &VenuePreview, v: &Value) -> Result<VenueReceipt> {
    let code = match &v["result"] {
        Value::Bool(true) => "1".into(),
        Value::Bool(false) => "0".into(),
        result => text(result).unwrap_or_default().to_ascii_lowercase(),
    };
    if matches!(code.as_str(), "0" | "fail" | "failed" | "error" | "false") {
        return Err(Error::Business {
            operation: LABEL,
            code: 0,
        });
    }
    let success = matches!(code.as_str(), "1" | "true" | "ok" | "success");
    match preview {
        VenuePreview::Book { .. } if code == "100" => Ok(VenueReceipt::CaptchaRequired),
        VenuePreview::Book { .. } if success => {
            let order_id = text(&v["object"]["orderid"])
                .filter(|id| valid_id(id))
                .ok_or(Error::OutcomeUnknown(LABEL))?;
            Ok(VenueReceipt::Booked { order_id })
        }
        VenuePreview::Cancel(order)
            if success
                || (code == "100"
                    && matches!(
                        v["message"].as_str().or_else(|| v["msg"].as_str()),
                        Some("取消成功" | "订单取消成功" | "成功")
                    )) =>
        {
            Ok(VenueReceipt::Cancelled {
                order_id: order.id.clone(),
            })
        }
        _ => Err(Error::OutcomeUnknown(LABEL)),
    }
}

impl VenueDraft {
    pub fn preview(&self) -> &VenuePreview {
        &self.preview
    }
    fn valid(&self) -> Result<()> {
        if self.created.elapsed() >= Duration::from_secs(60) {
            return Err(Error::DraftExpired(LABEL));
        }
        Ok(())
    }
    /// 仅当场馆要求验证码时，使用新下单草稿读取 PNG 或 JPEG，验证码由用户填写。
    pub async fn captcha(&self) -> Result<Vec<u8>> {
        self.valid()?;
        if !matches!(self.preview, VenuePreview::Book { .. }) {
            return Err(Error::Input("取消不需要验证码"));
        }
        let response = self
            .client
            .get(format!("{BASE}/web/login/yzm"))
            .header("Referer", HOME)
            .send()
            .await?;
        via_gateway(&response)?;
        let bytes = body(response, "场馆验证码", 256 * 1024).await?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") && !bytes.starts_with(b"\xff\xd8\xff") {
            return Err(Error::Schema("场馆验证码"));
        }
        Ok(bytes)
    }
    pub async fn confirm(self) -> Result<VenueReceipt> {
        self.confirm_with_captcha("").await
    }
    /// 消费草稿，只发送一次。结果未知时，先查询本人订单，不能自动重试。
    pub async fn confirm_with_captcha(self, captcha: &str) -> Result<VenueReceipt> {
        self.valid()?;
        if captcha.len() > 64
            || captcha.chars().any(char::is_control)
            || (!captcha.is_empty() && matches!(self.preview, VenuePreview::Cancel(_)))
        {
            return Err(Error::Input("验证码"));
        }
        if !signed_in(&self.ctx, &self.client).await? {
            return Err(Error::DraftExpired(LABEL));
        }
        let request = match &self.preview {
            VenuePreview::Book {
                project,
                date,
                slots,
            } => {
                let ids: Vec<_> = slots.iter().map(|s| s.stock_id).collect();
                if booking(&self.client, *project, *date, &ids).await? != self.preview {
                    return Err(Error::DraftExpired(LABEL));
                }
                let stock: serde_json::Map<_, _> = ids
                    .iter()
                    .map(|id| (id.to_string(), Value::String("1".into())))
                    .collect();
                let param = serde_json::json!({"stock":stock,"address":project.to_string(),"venueReason":"","fileUrl":"","extend":{}});
                self.client
                    .post(endpoint(100, registry::Effect::Write)?)
                    .header("Referer", HOME)
                    .form(&[("param", param.to_string().as_str()), ("yzm", captcha)])
            }
            VenuePreview::Cancel(order) => {
                if cancellation(&self.client, &order.id).await? != self.preview {
                    return Err(Error::DraftExpired(LABEL));
                }
                self.client
                    .post(endpoint(67, registry::Effect::Write)?)
                    .header("Referer", registry::url(66))
                    .header("Origin", BASE)
                    .header("X-Requested-With", "XMLHttpRequest")
                    .form(&[("orderid", order.id.as_str()), ("json", "true")])
            }
        };
        self.valid()?;
        let response = request
            .send_once()
            .await
            .map_err(|_| Error::OutcomeUnknown(LABEL))?;
        via_gateway(&response).map_err(|_| Error::OutcomeUnknown(LABEL))?;
        let bytes = body(response, LABEL, 256 * 1024)
            .await
            .map_err(|_| Error::OutcomeUnknown(LABEL))?;
        let v = serde_json::from_slice(&bytes).map_err(|_| Error::OutcomeUnknown(LABEL))?;
        receipt(&self.preview, &v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn context() -> AccountContext {
        AccountContext::builder(crate::Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
    }

    #[test]
    fn venue_return_requires_registered_gateway_and_exact_entry() {
        let entry = Url::parse(ENTRY).unwrap();
        let target = Url::parse(CALLBACK).unwrap();
        assert!(venue_redirect(VPN, &entry, &target));
        assert!(!venue_redirect(AccessMode::Direct, &entry, &target));
        assert!(!venue_redirect(
            VPN,
            &Url::parse(&ENTRY.replace("1659", "1660")).unwrap(),
            &target
        ));
        for path in [
            "/web/order/tobook",
            "/web/order/delorder.html",
            "/web/index.html?act=cancel",
            "/web/cas/oauth2url.html?url=external",
        ] {
            assert!(!venue_redirect(
                VPN,
                &entry,
                &Url::parse(&format!("{BASE}{path}")).unwrap()
            ))
        }
        for id in [66, 67, 100] {
            let operation = registry::operation(id);
            let logical = Url::parse(endpoint(id, operation.effect).unwrap()).unwrap();
            let target = crate::webvpn::address(VPN, &logical).unwrap();
            assert!(origin_is(&target, WEBVPN));
            assert_eq!(crate::webvpn::decode(&target).unwrap(), logical);
        }
    }

    #[test]
    fn require_authenticated_owner_and_identifiable_orders() {
        let ctx = context();
        let page = "<input id=userno value='00123'>";
        assert!(matches!(account_matches(&ctx, page), Err(Error::Identity)));
        assert!(!ctx.has_student_number());
        ctx.check_student_number("00123").unwrap();
        assert!(account_matches(&ctx, page).unwrap());
        assert!(matches!(
            account_matches(&ctx, "<input id=userno value='123'>"),
            Err(Error::Identity)
        ));
        assert!(!account_matches(&ctx, "<input name=userno>").unwrap());
        assert!(matches!(
            account_matches(&ctx, "<input id=userno value='other'>"),
            Err(Error::Identity)
        ));
        assert!(orders(&json!([])).unwrap().is_empty());
        for v in [
            json!({}),
            json!([{"orderid":"1"}]),
            json!([{"status":1}]),
            json!([{"status":0,"orderid":"invalid&order"}]),
        ] {
            assert!(orders(&v).is_err());
        }
    }

    #[tokio::test]
    async fn no_plaintext_account_requests_or_invalid_selections() {
        let svc = context().services().policy(AccessPolicy::Direct);
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert!(matches!(
            svc.venues().orders().await,
            Err(Error::UnsupportedRoute)
        ));
        assert!(matches!(
            svc.venues().orders().page(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            svc.venues().book(1, day, &[3]).await,
            Err(Error::UnsupportedRoute)
        ));
        assert!(matches!(
            svc.venues().cancel("abc").await,
            Err(Error::UnsupportedRoute)
        ));
        assert!(matches!(
            svc.venues().cancel("!").await,
            Err(Error::Input(_))
        ));
        for ids in [&[][..], &[0], &[3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]] {
            assert!(selection(1, ids).is_err())
        }
        assert!(selection(0, &[1]).is_err());
    }

    #[test]
    fn stale_or_ambiguous_inventory_is_rejected() {
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let row = json!({"stockid":7,"status":"1","sname":"A","stock":{"s_date":"2026-01-01","time_no":"08:00","price":"1.00"}});
        let mut v = json!({"object":[row]});
        let before = inventory(&v, day, &[7]).unwrap();
        assert!(inventory(&v, day.succ_opt().unwrap(), &[7]).is_err());
        assert!(inventory(&v, day, &[8]).is_err());
        assert!(inventory(&json!({"object":[row,row]}), day, &[7]).is_err());
        v["object"][0]["stock"]["price"] = json!("2.00");
        assert!(inventory(&v, day, &[7]).unwrap() != before);
        v["object"][0]["status"] = json!(0);
        assert!(inventory(&v, day, &[7]).is_err());
    }

    #[test]
    fn confirmation_never_guesses_unknown_outcome() {
        let order = orders(&json!([{"status":"1","orderid":"abc"}]))
            .unwrap()
            .remove(0);
        let cancel = VenuePreview::Cancel(order);
        let book = VenuePreview::Book {
            project: 2,
            date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            slots: vec![],
        };
        assert!(matches!(
            receipt(&book, &json!({"result":100})),
            Ok(VenueReceipt::CaptchaRequired)
        ));
        assert!(matches!(
            receipt(&book, &json!({"result":1})),
            Err(Error::OutcomeUnknown(_))
        ));
        assert!(matches!(
            receipt(&book, &json!({"result":"1","object":{"orderid":8}})),
            Ok(VenueReceipt::Booked { .. })
        ));
        assert!(matches!(
            receipt(&cancel, &json!({"result":100,"message":"取消不成功"})),
            Err(Error::OutcomeUnknown(_))
        ));
        assert!(matches!(
            receipt(&cancel, &json!({"result":true})),
            Ok(VenueReceipt::Cancelled { .. })
        ));
    }
}
