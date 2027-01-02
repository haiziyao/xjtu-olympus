use super::token::SiteToken;
use super::*;
use crate::{SsoGrant, SsoSite};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Datelike;
use url::Url;
const TOKEN_URL: &str = "https://ncard.xjtu.edu.cn/berserker-auth/oauth/token";
const BASIC_AUTH: &str =
    "Basic bW9iaWxlX3NlcnZpY2VfcGxhdGZvcm06bW9iaWxlX3NlcnZpY2VfcGxhdGZvcm1fc2VjcmV0";
const CHARGE_BASIC_AUTH: &str = "Basic Y2hhcmdlOmNoYXJnZV9zZWNyZXQ=";

const SSO: &str = "https://egc.xjtu.edu.cn/sso/login";
const RECEIVE: &str = "https://egc.xjtu.edu.cn/page/cas/receiveCas.html";
const INCOME: [&str; 6] = ["充值", "圈存", "退款", "补助", "recharge", "refund"];
const EXPENSE: [&str; 5] = ["消费", "支出", "扣款", "consume", "expense"];

/// Keeps the server's sign, then falls back to known income/expense markers.
fn signed_amount(amount: i64, type_name: &str) -> i64 {
    if amount < 0 {
        return amount;
    }
    let normalized = type_name.to_lowercase();
    if INCOME.iter().any(|marker| normalized.contains(marker)) {
        return amount.abs();
    }
    // A QR debit may be an unsigned magnitude. Do not treat every 支付
    // or an unrecognized reversal as an expense.
    if normalized == "二维码支付" || EXPENSE.iter().any(|marker| normalized.contains(marker)) {
        return -amount.abs();
    }
    amount
}
pub fn parse_weeks(text: &str) -> std::result::Result<Vec<u8>, String> {
    let mut weeks = vec![];
    let text = text.replace(['，', '、', ';', '；'], ",").replace('周', "");
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let odd = part.contains('单');
        let even = part.contains('双');
        let clean = part.replace(['(', ')', '（', '）', '单', '双', ' '], "");
        let values: Vec<_> = clean.split('-').collect();
        if values.len() > 2 {
            return Err("课表周次格式不受支持".into());
        }
        let start: u8 = values[0].parse().map_err(|_| "课表周次格式不受支持")?;
        let end: u8 = values
            .last()
            .unwrap()
            .parse()
            .map_err(|_| "课表周次格式不受支持")?;
        if start == 0 || start > end || end > 60 {
            return Err("课表周次超出范围".into());
        }
        weeks.extend((start..=end).filter(|w| (!odd || w % 2 == 1) && (!even || w % 2 == 0)));
    }
    weeks.sort();
    weeks.dedup();
    Ok(weeks)
}
fn param(url: &Url, k: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, v)| key == k && !v.is_empty())
        .map(|(_, v)| v.into_owned())
}
fn attendance_base(site: SsoSite) -> &'static str {
    match site {
        SsoSite::Postgraduate => "https://yjs-kq.xjtu.edu.cn/sa",
        _ => "https://bk-kq.xjtu.edu.cn/sa",
    }
}
impl Services {
    pub(crate) async fn exchange(&self, site: SsoSite, grant: SsoGrant) -> Result<String> {
        match site {
            SsoSite::JwApp => super::academic::exchange_jwapp(self, grant).await,
            SsoSite::Sports => super::sports::exchange(self, grant).await,
            SsoSite::Hello => param(&grant.callback, "token").ok_or(Error::Authorization("学籍")),
            SsoSite::Portal => {
                let ticket =
                    param(&grant.callback, "ticket").ok_or(Error::Authorization("门户"))?;
                let token = ticket
                    .split('.')
                    .nth(1)
                    .and_then(|s| URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok())
                    .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
                    .and_then(|v| text(&v["idToken"]))
                    .ok_or(Error::Authorization("门户"))?;
                Ok(token)
            }
            SsoSite::Card => {
                let ticket =
                    param(&grant.callback, "ticket").ok_or(Error::Authorization("Card"))?;

                let v = grant
                    .requester
                    .post(TOKEN_URL)
                    .header("Authorization", BASIC_AUTH)
                    .form(&[
                        ("username", ticket.as_str()),
                        ("password", &ticket),
                        ("grant_type", "password"),
                        ("scope", "all"),
                        ("loginFrom", "h5"),
                        ("logintype", "sso"),
                        ("device_token", "h5"),
                        ("synAccessSource", "h5"),
                    ])
                    .send_json()
                    .await?;
                text(&v["access_token"]).ok_or(Error::Authorization("校园卡"))
            }
            SsoSite::Coupons => {
                let code = param(&grant.callback, "code").ok_or(Error::Authorization("Coupons"))?;

                let resp = grant
                    .requester
                    .post(SSO)
                    .query(&[
                        ("code", code),
                        (
                            "userType",
                            param(&grant.callback, "userType").unwrap_or_default(),
                        ),
                        (
                            "employeeNo",
                            param(&grant.callback, "employeeNo").unwrap_or_default(),
                        ),
                    ])
                    .header("Referer", RECEIVE)
                    .header("Origin", "https://egc.xjtu.edu.cn")
                    .header("X-Requested-With", "XMLHttpRequest")
                    .json(&json!({"json":true}))
                    .send()
                    .await?;
                if !resp.status().is_success() && !resp.status().is_redirection() {
                    return Err(crate::Error::Http("加餐券换票", resp.status()).into());
                }
                let t = if let Some(h) = resp
                    .headers()
                    .get("Authorization")
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| valid_token(s))
                {
                    h.to_owned()
                } else {
                    let bytes = resp.bytes().await.map_err(|_| Error::Schema("加餐券"))?;
                    token_from_bytes(&bytes).ok_or(Error::Authorization("加餐券"))?
                };
                Ok(t)
            }
            SsoSite::Undergraduate | SsoSite::Postgraduate => {
                let base = attendance_base(site);
                let ticket =
                    param(&grant.callback, "ticket").ok_or(Error::Authorization("课表"))?;
                let request =
                    param(&grant.callback, "loginRequestId").ok_or(Error::Authorization("课表"))?;
                let v = grant
                    .requester
                    .post(format!("{base}/auth/cas/exchange"))
                    .json(&json!({"loginRequestId":request,"ticket":ticket}))
                    .send_json()
                    .await?;
                let token = text(&v["data"]["tokenValue"]).ok_or(Error::Authorization("课表"))?;
                Ok(token)
            }
        }
    }
}
pub(super) struct Hello<'a>(&'a Services);
pub struct PortalUser {
    pub name: String,
    pub user_no: String,
}
pub struct Timetable<'a>(&'a Services);
pub(super) struct Card<'a>(&'a Services);
pub(super) struct Coupons<'a>(&'a Services);
impl<'a> Sites<'a> {
    pub fn hello(&self) -> Hello<'a> {
        Hello(self.0)
    }
    pub fn attendance(&self) -> Timetable<'a> {
        Timetable(self.0)
    }
    pub fn ncard(&self) -> Card<'a> {
        Card(self.0)
    }
    pub fn egc(&self) -> Coupons<'a> {
        Coupons(self.0)
    }
}
#[derive(Debug, serde::Serialize)]
pub struct Enrollment {
    pub student_no: String,
    pub name: Option<String>,
    pub grade: Option<String>,
    pub campus: Option<String>,
    pub academy: Option<String>,
    pub department: Option<String>,
    pub major: Option<String>,
    pub class: Option<String>,
}
impl Hello<'_> {
    pub async fn enrollment(&self) -> Result<Enrollment> {
        let token = self.0.site_token(SsoSite::Hello).await?;
        let v = token
            .read(|client, t| {
                client
                    .get(registry::url(4))
                    .query(&[("synAccessSource", "pc")])
                    .header("access_token", t)
                    .header("access-token", t)
                    .header("systemtype", "yingxin_student_pc")
                    .header("synAccessSource", "pc")
            })
            .await?;
        let s = &v["data"]["studentBean"];
        let enrollment = Enrollment {
            student_no: text(&s["sno"])
                .or_else(|| text(&s["account"]))
                .ok_or(Error::Schema("学籍"))?,
            name: text(&s["name"]),
            grade: text(&s["grade"]),
            campus: text(&s["campusName"]),
            academy: text(&s["academyName"]),
            department: text(&s["departmentName"]),
            major: text(&s["professionName"]),
            class: text(&s["className"]),
        };
        self.0.ctx.check_student_number(&enrollment.student_no)?;
        Ok(enrollment)
    }
}
impl Profile<'_> {
    pub async fn student(&self) -> Result<Student> {
        self.0.site().lms().profile().await
    }
    pub async fn enrollment(&self) -> Result<Enrollment> {
        self.0.site().hello().enrollment().await
    }
}
#[derive(Debug, serde::Serialize)]
pub struct Transaction {
    pub cents: i64,
    pub time: String,
    pub merchant: Option<String>,
    pub kind: String,
}
impl Transaction {
    /// An unsigned amount alone does not distinguish income from an unknown card operation.
    pub fn is_income(&self) -> bool {
        let normalized = self.kind.to_lowercase();
        self.cents > 0 && INCOME.iter().any(|marker| normalized.contains(marker))
    }

    pub(super) fn from_card_row(row: &Value) -> Result<Self> {
        let kind = required(row, "turnoverType")?;
        Ok(Self {
            cents: signed_amount(cents(&row["tranamt"])?, &kind),
            time: required(row, "jndatetimeStr")?,
            merchant: text(&row["toMerchant"]),
            kind,
        })
    }
}
// The wallet and both totals must use one complete set of pages.
#[derive(Default)]
struct CardHistory {
    items: Vec<Transaction>,
    previous: Option<Vec<Value>>,
    total: Option<usize>,
}
impl CardHistory {
    fn append(&mut self, response: &Value) -> Result<bool> {
        let total = required(response, "total")?
            .parse::<usize>()
            .map_err(|_| Error::Schema("流水总数"))?;
        let batch = rows(response, &["records"])?;
        if self.total.is_some_and(|n| n != total)
            || self.previous.as_ref() == Some(&batch)
            || batch.is_empty() && self.items.len() < total
            || batch.len() > total.saturating_sub(self.items.len())
        {
            return Err(Error::Schema("流水分页"));
        }
        for row in &batch {
            self.items.push(Transaction::from_card_row(row)?);
        }
        self.total = Some(total);
        self.previous = Some(batch);
        Ok(self.items.len() == total)
    }
}
fn cents(v: &Value) -> Result<i64> {
    text(v)
        .and_then(|s| s.parse().ok())
        .ok_or(Error::Schema("金额"))
}
impl Card<'_> {
    pub(crate) async fn token(&self) -> Result<SiteToken> {
        self.0.site_token(SsoSite::Card).await
    }
    async fn data(&self, url: &str, t: &SiteToken) -> Result<Value> {
        let mut v = t
            .read(|client, value| {
                client
                    .get(url)
                    .header("Synjones-Auth", format!("bearer {value}"))
                    .header("synAccessSource", "h5")
            })
            .await?;
        if text(&v["code"]).as_deref() != Some("200") {
            return Err(Error::Authorization("校园卡"));
        }
        Ok(v["data"].take())
    }
    pub(crate) async fn balance_with(&self, t: &SiteToken) -> Result<i64> {
        cents(
            &self
                .data(&format!("{}?synAccessSource=h5", registry::url(51)), t)
                .await?["card"][0]["elec_accamt"],
        )
    }
    pub async fn balance(&self) -> Result<i64> {
        self.balance_with(&self.token().await?).await
    }
    pub(crate) async fn history(
        &self,
        t: &SiteToken,
        range: DateRange,
    ) -> Result<Vec<Transaction>> {
        let mut history = CardHistory::default();
        for p in 1..=100 {
            let url = format!(
                "{}?timeFrom={}&timeTo={}&current={p}&size=30&synAccessSource=h5",
                registry::url(52),
                range.start,
                range.end
            );
            if history.append(&self.data(&url, t).await?)? {
                return Ok(history.items);
            }
        }
        Err(Error::Schema("流水分页"))
    }
    pub async fn transactions(&self, r: DateRange) -> Result<Vec<Transaction>> {
        self.history(&self.token().await?, r).await
    }
    pub async fn electricity_items(&self) -> Result<Value> {
        let token = self.token().await?;
        let url = registry::read_url(115, registry::Auth::Card)?;
        let mut v = token
            .read(|client, value| {
                client
                    .get(url)
                    .header("Authorization", CHARGE_BASIC_AUTH)
                    .header("synjones-auth", format!("bearer {value}"))
                    .header("synAccessSource", "h5")
            })
            .await?;
        if let Some(code) = text(&v["code"])
            && matches!(code.as_str(), "401" | "403")
        {
            return Err(Error::Authorization("校园卡"));
        }
        if v.get("list").is_some_and(Value::is_array) {
            return Ok(v["list"].take());
        }
        if v.get("data").is_some_and(|d| d.get("list").is_some_and(Value::is_array)) {
            return Ok(v["data"]["list"].take());
        }
        if v.get("data").is_some_and(Value::is_array) {
            return Ok(v["data"].take());
        }
        if text(&v["code"]).as_deref() == Some("401") || text(&v["msg"]).is_some_and(|m| m.contains("令牌") || m.contains("登录")) {
            return Err(Error::Authorization("校园卡"));
        }
        Err(Error::Schema("缴费项目列表"))
    }
    pub async fn electricity_query(&self, params: &[(String, String)]) -> Result<Value> {
        let token = self.token().await?;
        let url = registry::read_url(116, registry::Auth::Card)?;
        let mut v = token
            .read(|client, value| {
                client
                    .post(url)
                    .header("Authorization", CHARGE_BASIC_AUTH)
                    .header("synjones-auth", format!("bearer {value}"))
                    .header("synAccessSource", "h5")
                    .form(params)
            })
            .await?;
        if let Some(code) = text(&v["code"]) {
            if matches!(code.as_str(), "401" | "403") {
                return Err(Error::Authorization("校园卡"));
            }
            if code != "200" {
                return Err(Error::Business {
                    operation: "宿舍电费查询",
                    code: code.parse().unwrap_or(-1),
                });
            }
        }
        if let Some(map) = v.get_mut("map").filter(|m| !m.is_null()) {
            return Ok(map.take());
        }
        if v.get("data").is_some_and(|d| !d.is_null()) {
            return Ok(v["data"].take());
        }
        Err(Error::Schema("宿舍电费"))
    }
}
impl Coupons<'_> {
    pub async fn available(&self) -> Result<Vec<Value>> {
        let token = self.0.site_token(SsoSite::Coupons).await?;
        let mut out = vec![];
        for page in 1..=50 {
            let query = json!({
                "pageNum": page, "pageSize": 30, "json": true,
                "obj": {"typeId": 4, "status": "1", "count": "1", "expired": "3"}
            });
            let v = token
                .read(|client, value| {
                    client
                        .post(registry::url(53))
                        .header("Authorization", value)
                        .json(&query)
                })
                .await?;
            let batch = rows(&v, &["data", "records", "list", "rows", "dataList"])?;
            if !batch.is_empty() && out.ends_with(&batch) {
                break;
            }
            let done = batch.len() < 30;
            out.extend(batch);
            if done {
                return Ok(out);
            }
        }
        Err(Error::Schema("加餐券分页"))
    }
}
impl Finance<'_> {
    pub async fn balance(&self) -> Result<i64> {
        self.0.site().ncard().balance().await
    }
    pub async fn coupons(&self) -> Result<Vec<Value>> {
        self.0.site().egc().available().await
    }
    pub async fn transactions(&self, r: DateRange) -> Result<Vec<Transaction>> {
        self.0.site().ncard().transactions(r).await
    }
    pub async fn electricity_items(&self) -> Result<Value> {
        self.0.site().ncard().electricity_items().await
    }
    pub async fn electricity_query(&self, params: &[(String, String)]) -> Result<Value> {
        self.0.site().ncard().electricity_query(params).await
    }
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawClass {
    course_name: String,
    teacher_name: Option<String>,
    classroom_name: Option<String>,
    day_of_week: u8,
    start_section: u8,
    end_section: u8,
    week_ranges: String,
}
#[derive(Debug, serde::Serialize)]
pub struct Class {
    pub date: NaiveDate,
    pub course: String,
    pub teacher: Option<String>,
    pub room: Option<String>,
    pub start: u8,
    pub end: u8,
}
fn expand(first: NaiveDate, r: DateRange, list: Vec<RawClass>) -> Result<Vec<Class>> {
    let mut out = vec![];
    for c in list {
        if !(1..=7).contains(&c.day_of_week)
            || c.start_section == 0
            || c.end_section < c.start_section
            || c.end_section > 16
        {
            return Err(Error::Schema("节次"));
        }
        for week in parse_weeks(&c.week_ranges).map_err(|_| Error::Schema("周次"))? {
            let date = first
                .checked_add_signed(chrono::Duration::days(
                    7 * (i64::from(week) - 1) + i64::from(c.day_of_week)
                        - i64::from(first.weekday().number_from_monday()),
                ))
                .ok_or(Error::Schema("日期"))?;
            if r.contains(date) {
                out.push(Class {
                    date,
                    course: c.course_name.clone(),
                    teacher: c.teacher_name.clone(),
                    room: c.classroom_name.clone(),
                    start: c.start_section,
                    end: c.end_section,
                })
            }
        }
    }
    out.sort_by_key(|c| (c.date, c.start));
    Ok(out)
}

struct TimetablePlan {
    calendar: Vec<(NaiveDate, NaiveDate)>,
    requests: Vec<(NaiveDate, String)>,
}

fn timetable_plan(semesters: &Value, r: DateRange) -> Result<TimetablePlan> {
    let mut calendar = Vec::new();
    let mut requests = Vec::new();
    for row in rows(semesters, &["data"])? {
        let first = date(&required(&row, "startDate")?)?;
        let end = date(&required(&row, "endDate")?)?;
        if first > end {
            // A malformed historical or future row must not block today's login.
            if first > r.end || end < r.start {
                continue;
            }
            return Err(Error::Schema("学期日期"));
        }
        calendar.push((first, end));
        if first <= r.end && end >= r.start {
            requests.push((first, required(&row, "semesterId")?));
        }
    }
    if requests.is_empty() {
        return Err(Error::Input("所选日期无课表学期"));
    }
    // Bounded caches need the requested and neighboring terms first. Stable
    // sorting preserves server order for all terms intersecting the request.
    calendar.sort_by_key(|&(first, end)| {
        if first > r.end {
            first - r.end
        } else if end < r.start {
            r.start - end
        } else {
            chrono::Duration::zero()
        }
    });
    Ok(TimetablePlan { calendar, requests })
}

impl Timetable<'_> {
    pub async fn classes(&self, r: DateRange) -> Result<Vec<Class>> {
        Ok(self.classes_with_terms(r).await?.0)
    }

    /// Return only terms intersecting the query, even when that week has no classes.
    pub async fn classes_with_terms(
        &self,
        r: DateRange,
    ) -> Result<(Vec<Class>, Vec<(NaiveDate, NaiveDate)>)> {
        let (classes, mut terms) = self.classes_with_calendar(r).await?;
        terms.retain(|&(first, end)| first <= r.end && end >= r.start);
        Ok((classes, terms))
    }

    /// Return the published calendar (nearest terms first) alongside classes in
    /// the query. Only intersecting semesters require a course request. Dates
    /// outside all semesters return the same input error as `classes_with_terms`.
    pub async fn classes_with_calendar(
        &self,
        r: DateRange,
    ) -> Result<(Vec<Class>, Vec<(NaiveDate, NaiveDate)>)> {
        let site = if self.0.graduate {
            SsoSite::Postgraduate
        } else {
            SsoSite::Undergraduate
        };
        let semesters = if self.0.graduate { 34 } else { 24 };
        let token = self.0.site_token(site).await?;
        let get = |client: &Requester, operation: u8, value: &str| {
            client
                .get(registry::url(operation))
                .header("X-Business-Token", value)
        };
        let sem = token
            .read(|client, value| get(client, semesters, value))
            .await?;
        let plan = timetable_plan(&sem, r)?;
        let mut out = vec![];
        for (first, id) in plan.requests {
            let mut weekly = token
                .read(|client, value| {
                    get(client, semesters + 1, value).query(&[("semesterId", &id)])
                })
                .await?;
            let list = serde_json::from_value(weekly["data"]["courses"].take())
                .map_err(|_| Error::Schema("课表"))?;
            out.extend(expand(first, r, list)?);
        }
        Ok((out, plan.calendar))
    }
}

fn valid_token(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value.len() <= 16 * 1024 && !value.chars().any(char::is_control)
}

fn looks_like_jwt(value: &str) -> bool {
    let parts = value.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.len() <= 8 * 1024)
}

fn token_from_json(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return valid_token(text).then(|| text.to_string());
    }
    let object = value.as_object()?;
    for key in [
        "token",
        "accessToken",
        "access_token",
        "Authorization",
        "authorization",
        "jwt",
        "idToken",
    ] {
        if let Some(text) = object.get(key).and_then(Value::as_str)
            && valid_token(text)
        {
            return Some(text.to_string());
        }
    }
    if let Some(data) = object.get("data")
        && let Some(token) = token_from_json(data)
    {
        return Some(token);
    }
    object
        .values()
        .filter_map(Value::as_str)
        .find(|text| looks_like_jwt(text))
        .map(str::to_string)
}

fn token_from_bytes(bytes: &[u8]) -> Option<String> {
    if let Ok(value) = serde_json::from_slice::<Value>(bytes)
        && let Some(token) = token_from_json(&value)
    {
        return Some(token);
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    (looks_like_jwt(text) && valid_token(text)).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_includes_next_term_without_requesting_its_courses() {
        let semesters = json!({"data":[
            {"startDate":"2024-09-02","endDate":"2025-01-12"},
            {"startDate":"2027-02-24","endDate":"2027-06-30"},
            {"startDate":"2026-09-02","endDate":"2027-01-10","semesterId":"fall"}
        ]});
        let day = date("2027-01-10").unwrap();
        let plan = timetable_plan(&semesters, DateRange::new(day, day).unwrap()).unwrap();
        let start = date("2026-09-02").unwrap();
        assert_eq!(plan.requests, [(start, String::from("fall"))]);
        assert_eq!(plan.calendar.len(), 3);
        assert_eq!(plan.calendar[0], (start, day));
        assert_eq!(
            plan.calendar[1],
            (date("2027-02-24").unwrap(), date("2027-06-30").unwrap())
        );
        let holiday = date("2027-02-23").unwrap();
        assert!(matches!(
            timetable_plan(&semesters, DateRange::new(holiday, holiday).unwrap()),
            Err(Error::Input("所选日期无课表学期"))
        ));
    }

    #[test]
    fn calendar_preserves_both_intersecting_terms_and_rejects_reversed_dates() {
        let mut semesters = json!({"data":[
            {"startDate":"2026-07-01","endDate":"2026-07-26","semesterId":"summer"},
            {"startDate":"2026-03-02","endDate":"2026-06-30","semesterId":"spring"}
        ]});
        let range =
            DateRange::new(date("2026-06-30").unwrap(), date("2026-07-01").unwrap()).unwrap();
        let plan = timetable_plan(&semesters, range).unwrap();
        assert_eq!(plan.requests.len(), 2);
        assert_eq!(plan.requests[0].1, "summer");
        assert_eq!(plan.requests[1].1, "spring");
        assert_eq!(plan.calendar[0].0, range.end);
        assert_eq!(plan.calendar[1].1, range.start);
        semesters["data"][0]["endDate"] = json!("2026-06-30");
        assert!(matches!(
            timetable_plan(&semesters, range),
            Err(Error::Schema("学期日期"))
        ));
    }

    #[test]
    fn expand_odd_weeks_from_wednesday_with_inclusive_end() {
        let first = date("2026-09-02").unwrap();
        let end = date("2026-09-18").unwrap();
        let raw = RawClass {
            course_name: "A".into(),
            teacher_name: None,
            classroom_name: None,
            day_of_week: 5,
            start_section: 1,
            end_section: 2,
            week_ranges: "1-5周（单），3".into(),
        };
        let classes = expand(first, DateRange::new(first, end).unwrap(), vec![raw]).unwrap();
        assert_eq!(
            classes.iter().map(|c| c.date).collect::<Vec<_>>(),
            [date("2026-09-04").unwrap(), end]
        );
    }
    #[test]
    fn wallet_pages_accept_empty_or_complete_history_but_reject_partial_totals() {
        let page = |total: usize, cents: &[i64]| {
            let records = cents
                .iter()
                .map(|n| {
                    serde_json::json!({
                        "turnoverType": "二维码支付", "tranamt": n,
                        "jndatetimeStr": "2026-12-24 12:18:00"
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({"total":total, "records":records})
        };
        assert!(CardHistory::default().append(&page(0, &[])).unwrap());
        let first = || {
            let mut h = CardHistory::default();
            assert!(!h.append(&page(2, &[1460])).unwrap());
            h
        };
        let mut complete = first();
        assert!(complete.append(&page(2, &[-1200])).unwrap());
        assert_eq!(complete.items.iter().map(|t| t.cents).sum::<i64>(), -2660);
        for invalid in [
            page(2, &[]),
            page(2, &[1460]),
            page(3, &[100]),
            page(2, &[3, 4]),
        ] {
            assert!(matches!(
                first().append(&invalid),
                Err(Error::Schema("流水分页"))
            ));
        }
    }

    #[test]
    fn only_known_credits_get_a_plus_sign() {
        let income = |kind: &str, cents| {
            Transaction {
                cents,
                time: String::new(),
                merchant: None,
                kind: kind.into(),
            }
            .is_income()
        };
        assert!(income("消费退款", 100) && income("Recharge", 10));
        assert!(!income("未知", 100) && !income("二维码支付冲正", 100));
        assert!(!income("消费退款", -100) && !income("补助", 0));
    }

    #[test]
    fn refund_is_not_an_expense() {
        assert_eq!(signed_amount(100, "消费退款"), 100);
        assert_eq!(signed_amount(100, "二维码支付冲正"), 100);
        assert_eq!(signed_amount(100, "二维码支付"), -100);
        assert_eq!(signed_amount(-100, "二维码支付"), -100);
        assert_eq!(signed_amount(0, "二维码支付"), 0);
        assert_eq!(signed_amount(125, "消费"), -125);
        assert_eq!(signed_amount(-125, "消费"), -125);
    }
}
