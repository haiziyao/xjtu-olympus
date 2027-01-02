//! 体育业务。乐跑规则始终匿名，个人数据使用隔离的体育会话。
//!
//! ```no_run
//! use xjtu_login_core::service::prelude::*;
//! # async fn overview(ctx: &AccountContext) -> Result<()> {
//! let rules = PublicServices::new().sports().running().rules().await?;
//! let svc = ctx.services();
//! let fitness = svc.sports().fitness();
//! if let Some(year) = fitness.years().await?.first() {
//!     let report = fitness.result(&year.year).await?;
//! }
//! let announcements = fitness.notices().page(1).await?;
//! # Ok(()) }
//! ```
use super::{
    Error, NaiveDate, PublicServices, Result, Services, Value, Venues, public, registry, required,
    text,
};
use serde_json::json;
use std::{future::IntoFuture, pin::Pin};
mod reads;
mod session;
mod writes;
pub use reads::*;
use session::read;
pub(super) use session::{exchange, expired};
pub use writes::*;

/// 匿名体育入口，只包含公开的乐跑规则。
pub struct PublicSports;
pub struct PublicRunning;
pub struct Sports<'a>(&'a Services);
pub struct Fitness<'a>(&'a Services);
pub struct SportsCourses<'a>(&'a Services);
pub struct Running<'a>(&'a Services);

impl PublicServices {
    pub fn sports(&self) -> PublicSports {
        PublicSports
    }
}
impl PublicSports {
    pub fn running(&self) -> PublicRunning {
        PublicRunning
    }
}
impl PublicRunning {
    pub async fn rules(&self) -> Result<String> {
        public::running_rules().await
    }
}
impl Services {
    pub fn sports(&self) -> Sports<'_> {
        Sports(self)
    }
}
impl<'a> Sports<'a> {
    pub fn fitness(&self) -> Fitness<'a> {
        Fitness(self.0)
    }
    pub fn running(&self) -> Running<'a> {
        Running(self.0)
    }
    pub fn courses(&self) -> SportsCourses<'a> {
        SportsCourses(self.0)
    }
}

/// 体测学年。使用 year 查报告，name 仅供展示。
#[derive(Clone, serde::Serialize)]
pub struct FitnessYear {
    pub year: String,
    pub name: Option<String>,
    pub checked: Option<bool>,
}
/// 保留服务端分数字符串，未出分不补零。
#[derive(serde::Serialize)]
pub struct FitnessReport {
    pub total_score: Option<String>,
    pub total_grade: Option<String>,
    pub report_status: Option<String>,
    pub items: Vec<FitnessItem>,
}
#[derive(serde::Serialize)]
pub struct FitnessItem {
    pub number: u8,
    pub name: &'static str,
    pub score: Option<String>,
    pub converted: Option<String>,
    pub grade: Option<String>,
}
/// 通过 terms 获取的乐跑学期，不是教务学期。
#[derive(Clone, serde::Serialize)]
pub struct RunningTerm {
    pub id: String,
    pub name: Option<String>,
}
/// 平台未确认里程单位，不在本地换算。
#[derive(serde::Serialize)]
pub struct RunningScore {
    pub count: String,
    pub distance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub morning_count: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub morning_distance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_count: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_distance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<String>,
}
#[derive(serde::Serialize)]
pub struct RunningRecords {
    pub count: String,
    pub records: Vec<Value>,
}
#[derive(serde::Serialize)]
pub struct BookingTips {
    pub title: String,
    pub content: String,
}

fn identifier(s: &str) -> Result<&str> {
    let s = s.trim();
    if s.is_empty() || s.chars().any(char::is_control) {
        return Err(Error::Input("体育标识"));
    }
    Ok(s)
}
fn list(mut data: Value, keys: &[&str]) -> Result<Vec<Value>> {
    if let Value::Array(rows) = data {
        return Ok(rows);
    }
    for key in keys {
        if let Some(Value::Array(rows)) = data.get_mut(key) {
            return Ok(std::mem::take(rows));
        }
    }
    Err(Error::Schema("体育列表"))
}
fn fitness_years(data: Value) -> Result<Vec<FitnessYear>> {
    list(data, &["list"])?
        .into_iter()
        .map(|row| {
            Ok(FitnessYear {
                year: required(&row, "year_num")?,
                name: text(&row["name"]),
                checked: row["checked"].as_bool(),
            })
        })
        .collect()
}

fn appointment_dates(rows: Vec<Value>) -> Result<Vec<NaiveDate>> {
    let mut dates = Vec::new();
    for row in rows {
        let entries = row["appoint_date"]
            .as_array()
            .ok_or(Error::Schema("体测预约日期列表"))?;
        for raw in entries {
            let date = raw
                .as_str()
                .and_then(|value| value.parse::<NaiveDate>().ok())
                .ok_or(Error::Schema("体测预约日期"))?;
            if !dates.contains(&date) {
                dates.push(date);
            }
        }
    }
    Ok(dates)
}

fn report(data: Value) -> Result<FitnessReport> {
    if data.get("total_score").is_none() {
        return Err(Error::Schema("体测总分"));
    }
    let items = ITEMS
        .iter()
        .enumerate()
        .map(|(index, (key, name))| {
            let mut score = text(&data[format!("{key}_score")]);
            if *key == "bmi" {
                score = text(&data["bmi_score_new"]).or(score)
            }
            FitnessItem {
                number: index as u8 + 1,
                name,
                score,
                converted: text(&data[format!("{key}_score2")]),
                grade: text(&data[format!("{key}_grade")]),
            }
        })
        .collect();
    Ok(FitnessReport {
        total_score: text(&data["total_score"]),
        total_grade: text(&data["total_grade"]),
        report_status: text(&data["report_status"]),
        items,
    })
}

impl<'a> Fitness<'a> {
    /// 可查个人报告的学年。
    pub async fn years(&self) -> Result<Vec<FitnessYear>> {
        fitness_years(read(self.0, 68, &[("from", "1")]).await?)
    }
    pub async fn result(&self, year: &str) -> Result<FitnessReport> {
        report(read(self.0, 69, &[("year_num", identifier(year)?)]).await?)
    }
    /// 项目编号 1 至 7。返回本人的分项详情与测量记录。
    pub async fn item(&self, year: &str, item: u8) -> Result<Value> {
        if !(1..=7).contains(&item) {
            return Err(Error::Input("体测项目编号须为 1 至 7"));
        }
        let data = read(
            self.0,
            70,
            &[
                ("year_num", identifier(year)?),
                ("item_num", &item.to_string()),
            ],
        )
        .await?;
        if data.get("list").is_none() || data.get("info").is_none() {
            return Err(Error::Schema("体测项目"));
        }
        Ok(data)
    }
    /// 仅本人。左右眼字段保留服务端格式。
    pub async fn vision(&self, year: &str) -> Result<Value> {
        let data = read(
            self.0,
            71,
            &[
                ("year_num", identifier(year)?),
                ("student_num", ""),
                ("from", ""),
            ],
        )
        .await?;
        let obj = data.as_object().ok_or(Error::Schema("视力记录"))?;
        let side = |word: &str, label: &str, prefix: &str| {
            obj.keys()
                .any(|key| key.contains(word) || key.contains(label) || key.starts_with(prefix))
        };
        if !side("left", "左眼", "l_") || !side("right", "右眼", "r_") {
            return Err(Error::Schema("视力记录"));
        }
        Ok(data)
    }
    /// 体育站点公告，需要登录。默认第一个栏目、第 1 页。
    pub fn notices(&self) -> FitnessNotices<'a> {
        FitnessNotices {
            svc: self.0,
            page: 1,
            notice_type: 1,
            kind: String::new(),
        }
    }
    /// 体测计划，场地列表在 plan_class 中。
    pub async fn plans(&self) -> Result<Value> {
        let data = read(self.0, 73, &[]).await?;
        required(&data, "plan_id")?;
        if !data["plan_class"].is_array() {
            return Err(Error::Schema("体测计划"));
        }
        Ok(data)
    }
    /// 读取指定计划和场地的排期日期，按服务端顺序去重。
    /// 排期不保证有余位，具体场次请再用 [Self::slots] 查询。
    pub async fn available_dates(
        &self,
        plan_id: &str,
        location_id: &str,
    ) -> Result<Vec<NaiveDate>> {
        // 平台用约定日期切换到排期列表，调用者无需构造这个日期。
        let selector = NaiveDate::from_ymd_opt(2099, 1, 1).expect("valid calendar date");
        appointment_dates(self.slots(plan_id, location_id, selector).await?)
    }

    /// 一项计划中指定地点和日期的场次，不执行预约。
    pub async fn slots(
        &self,
        plan_id: &str,
        location_id: &str,
        date: NaiveDate,
    ) -> Result<Vec<Value>> {
        let data = read(
            self.0,
            74,
            &[
                ("plan_id", identifier(plan_id)?),
                ("location_id", identifier(location_id)?),
                ("date", &date.to_string()),
            ],
        )
        .await?;
        list(data, &[])
    }
    /// 预约须知。仅供展示，不表示当前有预约资格。
    pub async fn booking_tips(&self) -> Result<BookingTips> {
        let data = read(self.0, 77, &[]).await?;
        Ok(BookingTips {
            title: required(&data, "title")?,
            content: required(&data, "content")?,
        })
    }
    /// 仅查免测年度及可申请的类型。
    pub async fn exemption_years(&self) -> Result<Value> {
        read(self.0, 80, &[]).await
    }
}

#[must_use]
pub struct FitnessNotices<'a> {
    svc: &'a Services,
    page: u32,
    notice_type: u8,
    kind: String,
}
impl FitnessNotices<'_> {
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }
    /// 栏目编号限定为 1 或 2。
    pub fn notice_type(mut self, notice_type: u8) -> Self {
        self.notice_type = notice_type;
        self
    }
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = kind.into();
        self
    }
}
impl<'a> IntoFuture for FitnessNotices<'a> {
    type Output = Result<Vec<Value>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if !(1..=2).contains(&self.notice_type) || self.page == 0 {
                return Err(Error::Input("体育公告栏目或页码"));
            }
            let data = read(
                self.svc,
                72,
                &[
                    ("notice_type", &self.notice_type.to_string()),
                    ("page", &self.page.to_string()),
                    ("type", &self.kind),
                ],
            )
            .await?;
            list(
                data,
                &[
                    "list",
                    "notice_list",
                    "news_list",
                    "notices",
                    "rows",
                    "news",
                    "notice",
                    "data",
                    "info",
                    "records",
                ],
            )
        })
    }
}

impl SportsCourses<'_> {
    /// 读取已核验身份的本人体育学籍信息。
    pub async fn student(&self) -> Result<Value> {
        read(self.0, 84, &[]).await
    }
}
impl Running<'_> {
    /// 使用与匿名入口相同的无凭据请求。
    pub async fn rules(&self) -> Result<String> {
        public::running_rules().await
    }
    pub async fn terms(&self) -> Result<Vec<RunningTerm>> {
        list(read(self.0, 96, &[]).await?, &[])?
            .into_iter()
            .map(|item| {
                Ok(RunningTerm {
                    id: required(&item, "id")?,
                    name: text(&item["name"]),
                })
            })
            .collect()
    }
    pub async fn score(&self, term: &str) -> Result<RunningScore> {
        let data = read(self.0, 97, &[("term_id", identifier(term)?)]).await?;
        Ok(RunningScore {
            count: required(&data, "total_score_num")?,
            distance: required(&data, "total_score_distance")?,
            morning_count: text(&data["morning_run_num"]),
            morning_distance: text(&data["morning_run_distance"]),
            activity_count: text(&data["activity_run_nm"])
                .or_else(|| text(&data["activity_run_num"])),
            activity_distance: text(&data["activity_run_distance"]),
            duration_sec: text(&data["total_score_time"]),
            score: text(&data["score"]),
        })
    }
    /// 仅查询本人记录，页码 1 至 200。
    pub async fn records(&self, term: &str, page: u32) -> Result<RunningRecords> {
        if !(1..=200).contains(&page) {
            return Err(Error::Input("乐跑页码须为 1 至 200"));
        }
        let data = read(
            self.0,
            98,
            &[("term_id", identifier(term)?), ("page", &page.to_string())],
        )
        .await?;
        Ok(RunningRecords {
            count: required(&data, "total_score_num")?,
            records: list(data, &["record_list"])?,
        })
    }
}
impl Venues<'_> {
    /// 体育系统中对本人可见的场馆，编号不可用于公开场馆项目。
    pub async fn facilities(&self) -> Result<Vec<Value>> {
        let data = read(self.0, 85, &[]).await?;
        list(
            data,
            &[
                "list",
                "stadium_list",
                "stadium",
                "stadiums",
                "venue_list",
                "data",
                "rows",
                "records",
                "site_list",
                "place_list",
                "stadiumList",
            ],
        )
    }
    /// 预约限制与说明。空列表不代表可预约。
    pub async fn restrictions(&self) -> Result<Value> {
        read(self.0, 86, &[]).await
    }
}
const ITEMS: [(&str, &str); 7] = [
    ("bmi", "身高体重"),
    ("vc", "肺活量"),
    ("jump", "立定跳远"),
    ("sit_and_reach", "坐位体前屈"),
    ("pull_and_sit", "引体向上 / 仰卧起坐"),
    ("50m", "50 米"),
    ("run", "800 / 1000 米"),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn appointment_dates_preserve_order_and_reject_invalid_rows() {
        let dates = appointment_dates(vec![
            json!({"appoint_date":["2026-12-26","2026-12-25"]}),
            json!({"appoint_date":["2026-12-26"]}),
        ])
        .unwrap();
        assert_eq!(
            dates.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["2026-12-26", "2026-12-25"]
        );
        assert!(
            appointment_dates(vec![json!({"appoint_date":[]})])
                .unwrap()
                .is_empty()
        );
        assert!(appointment_dates(vec![json!({"class_id":"x"})]).is_err());
        assert!(appointment_dates(vec![json!({"appoint_date":["2026-02-30"]})]).is_err());
    }

    #[test]
    fn identifiers_and_empty_results_are_not_fabricated() {
        assert_eq!(
            fitness_years(json!({"list":[{"year_num":2026}]})).unwrap()[0].year,
            "2026"
        );
        assert!(fitness_years(json!({"list":[{}]})).is_err());
        assert!(fitness_years(json!({"list":[]})).unwrap().is_empty());
        assert!(list(json!({"code":403}), &["list"]).is_err());
        assert!(report(json!({})).is_err());
        let entry = report(json!({"total_score":0,"bmi_score":75,"bmi_score_new":80})).unwrap();
        assert_eq!(entry.total_score.as_deref(), Some("0"));
        assert_eq!(entry.items[0].score.as_deref(), Some("80"));
        assert!(entry.items[1].score.is_none());
    }
    #[tokio::test]
    async fn validation_precedes_any_authentication() {
        let ctx = crate::AccountContext::new(crate::Account::new("demo", "test".into()).unwrap())
            .unwrap();
        let services = ctx.services().policy(crate::AccessPolicy::WebVpn);
        let fitness = services.sports().fitness();
        assert!(matches!(
            fitness.item("2025", 8).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            fitness.notices().notice_type(3).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            fitness.notices().page(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            services.sports().running().records("t", 201).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            fitness.years().await,
            Err(Error::UnsupportedRoute)
        ));
    }
}
