use super::token::SiteToken;
use super::*;
use crate::{SsoGrant, SsoSite};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Datelike;
use url::Url;
const TOKEN_URL: &str = "https://ncard.xjtu.edu.cn/berserker-auth/oauth/token";
const BASIC_AUTH: &str =
    "Basic bW9iaWxlX3NlcnZpY2VfcGxhdGZvcm06bW9iaWxlX3NlcnZpY2VfcGxhdGZvcm1fc2VjcmV0";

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
    if EXPENSE.iter().any(|marker| normalized.contains(marker)) {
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
        let mut out = vec![];
        let mut last = None;
        for p in 1..=100 {
            let url = format!(
                "{}?timeFrom={}&timeTo={}&current={p}&size=30&synAccessSource=h5",
                registry::url(52),
                range.start,
                range.end
            );
            let v = self.data(&url, t).await?;
            let total = required(&v, "total")?
                .parse::<usize>()
                .map_err(|_| Error::Schema("流水总数"))?;
            let batch = rows(&v, &["records"])?;
            if last.as_ref() == Some(&batch) || batch.is_empty() && out.len() < total {
                break;
            }
            for row in &batch {
                let kind = required(row, "turnoverType")?;
                out.push(Transaction {
                    cents: signed_amount(cents(&row["tranamt"])?, &kind),
                    time: required(row, "jndatetimeStr")?,
                    merchant: text(&row["toMerchant"]),
                    kind,
                })
            }
            if out.len() == total {
                return Ok(out);
            }
            last = Some(batch);
        }
        Err(Error::Schema("流水分页"))
    }
    pub async fn transactions(&self, r: DateRange) -> Result<Vec<Transaction>> {
        self.history(&self.token().await?, r).await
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
impl Timetable<'_> {
    pub async fn classes(&self, r: DateRange) -> Result<Vec<Class>> {
        Ok(self.classes_with_terms(r).await?.0)
    }

    /// Return the server's calendar even when there are no classes that week.
    pub async fn classes_with_terms(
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
        let mut out = vec![];
        let mut terms = Vec::new();
        for s in rows(&sem, &["data"])? {
            let first = date(&required(&s, "startDate")?)?;
            let end = date(&required(&s, "endDate")?)?;
            if first > r.end || end < r.start {
                continue;
            }
            terms.push((first, end));
            let id = required(&s, "semesterId")?;
            let mut weekly = token
                .read(|client, value| {
                    get(client, semesters + 1, value).query(&[("semesterId", &id)])
                })
                .await?;
            let list = serde_json::from_value(weekly["data"]["courses"].take())
                .map_err(|_| Error::Schema("课表"))?;
            out.extend(expand(first, r, list)?);
        }
        if terms.is_empty() {
            return Err(Error::Input("所选日期无课表学期"));
        }
        Ok((out, terms))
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
    fn refund_is_not_an_expense() {
        assert_eq!(signed_amount(100, "消费退款"), 100);
        assert_eq!(signed_amount(125, "消费"), -125);
        assert_eq!(signed_amount(-125, "消费"), -125);
    }
}
