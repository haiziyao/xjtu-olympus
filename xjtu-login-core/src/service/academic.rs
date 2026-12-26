use super::registry::{Auth, read_url};
use super::*;
use std::{borrow::Borrow, future::IntoFuture, pin::Pin};

pub(super) struct Jwxt<'a>(&'a Services);
impl<'a> Sites<'a> {
    pub(super) fn jwxt(&self) -> Jwxt<'a> {
        Jwxt(self.0)
    }
}
pub struct Grade {
    pub course: String,
    pub code: Option<String>,
    pub term: String,
    pub credits: Option<f64>,
    pub score: Option<String>,
    pub gpa: Option<f64>,
    pub passed: Option<bool>,
}
pub struct Exam {
    pub course: String,
    pub date: String,
    pub time: Option<String>,
    pub location: Option<String>,
    pub seat: Option<String>,
}
#[derive(Default)]
pub struct Summary {
    pub earned_credits: f64,
    pub mean: Option<f64>,
    pub gpa: Option<f64>,
    pub gpa_credits: f64,
    pub graded_credits: f64,
    pub incomplete: usize,
}
impl Summary {
    /// 仅统计可识别的记录，按学分加权。重修记录按教务返回的有效记录处理。
    pub fn calculate(rows: &[Grade]) -> Self {
        let mut out = Self::default();
        let (mut weighted, mut points) = (0., 0.);
        for g in rows {
            let Some(c) = g.credits.filter(|c| *c > 0.) else {
                out.incomplete += 1;
                continue;
            };
            if g.passed == Some(true) {
                out.earned_credits += c
            }
            if let Some(score) = g
                .score
                .as_ref()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| (0.0..=100.0).contains(n))
            {
                out.graded_credits += c;
                weighted += c * score;
            }
            if let Some(gpa) = g.gpa.filter(|x| *x >= 0.) {
                points += c * gpa;
                out.gpa_credits += c;
            }
            if g.passed.is_none() || g.gpa.is_none() {
                out.incomplete += 1
            }
        }
        if out.gpa_credits > 0. {
            out.gpa = Some(points / out.gpa_credits)
        }
        if out.graded_credits > 0. {
            out.mean = Some(weighted / out.graded_credits)
        }
        out
    }
}
/// 教室查询窗口。校区和楼宇使用教务字典编码，节次从 1 起且包含结束节次。
#[derive(Clone, Debug)]
pub struct RoomWindow {
    pub campus: String,
    pub building: String,
    pub date: NaiveDate,
    pub start: u8,
    pub end: u8,
}

/// 空闲教室。容量和显示名称在没有可靠数据时保持缺失。
#[derive(Clone, Debug)]
pub struct FreeRoom {
    pub name: String,
    pub campus: Option<String>,
    pub building: Option<String>,
    pub category: Option<String>,
    pub capacity: Option<u32>,
}

fn free_rooms(rows: &[Value]) -> Result<Vec<FreeRoom>> {
    let mut rooms = Vec::new();
    for row in rows {
        let name = required(row, "JASMC")?;
        if name.contains("测试专用") || text(&row["JASLXDM"]).is_none() {
            continue;
        }
        rooms.push(FreeRoom {
            name,
            campus: text(&row["XXXQDM_DISPLAY"]),
            building: text(&row["JXLDM_DISPLAY"]),
            category: text(&row["JASLXDM_DISPLAY"]),
            capacity: text(&row["SKZWS"]).and_then(|s| s.parse().ok()),
        });
    }
    Ok(rooms)
}

fn term_code(term: &str) -> Result<&str> {
    let term = term.trim();
    if term.is_empty() || term.contains(char::is_control) {
        return Err(Error::Input("学期"));
    }
    Ok(term)
}

fn grade_filters(term: Option<&str>) -> String {
    let condition =
        |k: &str, v: &str| json!({"name":k,"value":v,"builder":"equal","linkOpt":"AND"});
    let mut filters = vec![condition("SFYX", "1")];
    if let Some(t) = term {
        filters.push(condition("XNXQDM", t));
    }
    Value::Array(filters).to_string()
}

impl Jwxt<'_> {
    // 认证层的 probe 已通过 OP-017 校验本人身份，无需每次查询再取一次。
    async fn table(
        &self,
        operation: u8,
        table: &'static str,
        params: &[(&str, &str)],
    ) -> Result<Vec<Value>> {
        let url = read_url(operation, Auth::Jwxt)?;
        let mut out = Vec::new();
        for page in 1..=100 {
            let n = page.to_string();
            let mut data = params.to_vec();
            data.extend([("pageSize", "100"), ("pageNumber", &n)]);
            let v = self
                .0
                .client()
                .post(url)
                .header(
                    "Referer",
                    "https://jwxt.xjtu.edu.cn/jwapp/sys/homeapp/index.do",
                )
                .header("X-Requested-With", "XMLHttpRequest")
                .form(&data)
                .send_json()
                .await?;
            if v["code"] != 0 && v["code"] != "0" {
                return Err(Error::Authorization("教务"));
            }
            let t = &v["datas"][table];
            let batch = t["rows"].as_array().ok_or(Error::Schema(table))?;
            if !batch.is_empty() && out.ends_with(batch) {
                return Err(Error::Schema("教务重复分页"));
            }
            out.extend_from_slice(batch);
            let total = text(&t["totalSize"]).and_then(|v| v.parse::<usize>().ok());
            if total.map_or(batch.len() < 100, |size| out.len() >= size) {
                return Ok(out);
            }
            if batch.is_empty() {
                break;
            }
        }
        Err(Error::Schema("教务分页未完成"))
    }
    pub async fn term(&self) -> Result<String> {
        let data = self.table(18, "dqxnxq", &[]).await?;
        required(data.first().ok_or(Error::Schema("当前学期"))?, "DM")
    }
    pub async fn grades(&self, term: Option<&str>) -> Result<Vec<Grade>> {
        let term = term.map(term_code).transpose()?;
        let data = self
            .table(19, "xscjcx", &[("querySetting", &grade_filters(term))])
            .await?;
        data.iter()
            .map(|r| {
                let actual = required(r, "XNXQDM")?;
                if term.is_some_and(|expected| actual != expected) {
                    return Err(Error::Schema("教务成绩学期不匹配"));
                }
                Ok(Grade {
                    course: required(r, "KCM")?,
                    code: text(&r["KCH"]),
                    term: actual,
                    credits: number(&r["XF"]),
                    score: text(&r["ZCJ"]),
                    gpa: number(&r["XFJD"]),
                    passed: match text(&r["SFJG"]).as_deref() {
                        Some("1") => Some(true),
                        Some("0") => Some(false),
                        _ => None,
                    },
                })
            })
            .collect()
    }
    pub async fn exams(&self, term: &str) -> Result<Vec<Exam>> {
        let term = term_code(term)?;
        let data = self
            .table(
                20,
                "wdksap",
                &[("XNXQDM", term), ("*order", "-KSRQ,-KSSJMS")],
            )
            .await?;
        data.iter()
            .map(|r| {
                Ok(Exam {
                    course: required(r, "KCM")?,
                    date: required(r, "KSRQ")?,
                    time: text(&r["KSSJMS"]),
                    location: text(&r["JASMC"]),
                    seat: text(&r["ZWH"]),
                })
            })
            .collect()
    }
    pub async fn evaluations(&self, term: &str) -> Result<Vec<Value>> {
        let term = term_code(term)?;
        let mut out = vec![];
        for k in ["01", "05"] {
            let batch = self
                .table(
                    21,
                    "cxdwpj",
                    &[
                        ("PGLXDM", k),
                        ("SFPG", "0"),
                        ("SFKF", "1"),
                        ("SFFB", "1"),
                        ("XNXQDM", term),
                    ],
                )
                .await?;
            for row in batch {
                if !out.contains(&row) {
                    out.push(row)
                }
            }
        }
        Ok(out)
    }
    pub async fn rooms(
        &self,
        campus: &str,
        building: &str,
        date: NaiveDate,
        start: u8,
        end: u8,
    ) -> Result<Vec<Value>> {
        let campus = campus.trim();
        let building = building.trim();
        if campus.is_empty() || building.is_empty() {
            return Err(Error::Input("校区与楼宇"));
        }
        if start == 0 || end < start {
            return Err(Error::Input("节次"));
        }
        self.table(
            22,
            "cxkxjs",
            &[
                ("XXXQDM", campus),
                ("JXLDM", building),
                ("KXRQ", &date.to_string()),
                ("KSJC", &start.to_string()),
                ("JSJC", &end.to_string()),
            ],
        )
        .await
    }
}
// 查询持有 Services 的借用，因而可以跨过临时 academic() 外观的生命周期。
macro_rules! term_query {
    ($name:ident, $row:ty) => {
        #[must_use = "查询在 await 时才会执行"]
        pub struct $name<'a> {
            svc: &'a Services,
            term: Option<String>,
        }
        impl $name<'_> {
            /// 指定教务学期代码。连续调用时使用最后一次给出的值。
            pub fn term(mut self, term: impl Into<String>) -> Self {
                self.term = Some(term.into());
                self
            }
        }
        impl<'a> IntoFuture for $name<'a> {
            type Output = Result<Vec<$row>>;
            type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
            fn into_future(self) -> Self::IntoFuture {
                Box::pin(self.run())
            }
        }
    };
}

mod graduate;
pub(crate) use graduate::gmis_redirect;
mod mobile;
pub(super) use mobile::exchange_jwapp;

term_query!(GradesQuery, Grade);
term_query!(MobileGradesQuery, Grade);
term_query!(ExamsQuery, Exam);

impl GradesQuery<'_> {
    async fn run(self) -> Result<Vec<Grade>> {
        if self.svc.graduate {
            let filter = self.term.as_deref().map(term_code).transpose()?;
            return graduate::grades(self.svc, filter).await;
        }
        self.svc
            .academic()
            .source()?
            .grades(self.term.as_deref())
            .await
    }
}

impl ExamsQuery<'_> {
    async fn run(self) -> Result<Vec<Exam>> {
        let source = self.svc.academic().source()?;
        let term = match self.term {
            Some(term) => term,
            None => source.term().await?,
        };
        source.exams(&term).await
    }
}

impl<'a> Academic<'a> {
    pub(super) fn source(&self) -> Result<Jwxt<'a>> {
        if self.0.graduate {
            return Err(Error::Unsupported("研究生教务"));
        }
        Ok(self.0.site().jwxt())
    }

    /// 当前教务学期代码。考勤和体育系统使用各自的学期编号。
    pub async fn current_term(&self) -> Result<String> {
        self.source()?.term().await
    }

    /// 与 [Self::current_term] 相同。
    pub async fn term(&self) -> Result<String> {
        self.current_term().await
    }

    /// 默认读取所有学期的有效成绩，使用 [GradesQuery::term] 限定学期。
    /// 显式选择 [Services::postgraduate] 后仅读取研究生成绩页，按学期本地筛选。
    /// 研究生必修环节没有学期，未指定学期时才包含。页面未提供的绩点与通过标记保持 None。
    ///
    /// ```no_run
    /// use xjtu_login_core::service::prelude::*;
    /// # async fn query(svc: Services) -> Result<()> {
    /// let all = svc.academic().grades().await?;
    /// let term = svc.academic().current_term().await?;
    /// let grades = svc.academic().grades().term(&term).await?;
    /// let exams = svc.academic().exams().term(term).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn grades(&self) -> GradesQuery<'a> {
        GradesQuery {
            svc: self.0,
            term: None,
        }
    }

    /// 单独读取本科移动教务成绩，使用直连和独立的站点授权。
    /// 远端返回所有学期，`term` 在本地按学期代码精确匹配，不与 [Self::grades] 合并。
    ///
    /// ```no_run
    /// use xjtu_login_core::service::prelude::*;
    /// # async fn example(svc: Services) -> Result<()> {
    /// let all = svc.academic().mobile_grades().await?;
    /// let filtered = svc.academic().mobile_grades().term("2025-2026-1").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn mobile_grades(&self) -> MobileGradesQuery<'a> {
        MobileGradesQuery {
            svc: self.0,
            term: None,
        }
    }

    /// 默认查询当前学期考试。显式指定 [ExamsQuery::term] 时不再请求当前学期。
    pub fn exams(&self) -> ExamsQuery<'a> {
        ExamsQuery {
            svc: self.0,
            term: None,
        }
    }

    /// 只读获取指定学期尚未完成的评教任务。
    pub async fn evaluations(&self, term: impl AsRef<str>) -> Result<Vec<Value>> {
        self.source()?.evaluations(term.as_ref()).await
    }

    /// 按校区、楼宇、日期与节次查询空闲教室。
    pub async fn free_rooms(&self, window: impl Borrow<RoomWindow>) -> Result<Vec<FreeRoom>> {
        let w = window.borrow();
        let rows = self
            .source()?
            .rooms(&w.campus, &w.building, w.date, w.start, w.end)
            .await?;
        free_rooms(&rows)
    }

    pub async fn summary(&self) -> Result<Summary> {
        if self.0.graduate {
            return Err(Error::Unsupported("研究生成绩统计"));
        }
        Ok(Summary::calculate(&self.grades().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn services() -> Services {
        AccountContext::builder(crate::Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
            .services()
    }

    #[test]
    fn optional_term_is_added_to_effective_grades_only_when_requested() {
        let parse = |term| serde_json::from_str::<Value>(&grade_filters(term)).unwrap();
        let base = parse(None);
        assert_eq!(base.as_array().unwrap().len(), 1);
        assert_eq!(base[0]["name"], "SFYX");
        assert_eq!(base[0]["value"], "1");
        let filtered = parse(Some("2025-2026-1"));
        assert_eq!(filtered[0], base[0]);
        assert_eq!(filtered[1]["name"], "XNXQDM");
        assert_eq!(filtered[1]["value"], "2025-2026-1");
    }

    #[tokio::test]
    async fn explicit_empty_terms_are_rejected_without_current_term_lookup() {
        let svc = services();
        let grades = svc.academic().grades().term("example").term(" ");
        let exams = svc.academic().exams().term("");
        assert!(matches!(grades.await, Err(Error::Input("学期"))));
        assert!(matches!(exams.await, Err(Error::Input("学期"))));
        assert!(matches!(
            svc.academic().evaluations(" ").await,
            Err(Error::Input("学期"))
        ));
    }

    #[tokio::test]
    async fn mobile_grade_preconditions_precede_authorization() {
        let svc = services();
        assert!(matches!(
            svc.academic().mobile_grades().term(" ").await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            svc.clone()
                .policy(crate::AccessPolicy::WebVpn)
                .academic()
                .mobile_grades()
                .await,
            Err(Error::UnsupportedRoute)
        ));
        assert!(matches!(
            svc.postgraduate().academic().mobile_grades().await,
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn resolves_room_names_and_optional_capacity_without_inventing_zeroes() {
        let rooms = free_rooms(&[
            json!({"JASMC":"101", "JASLXDM":"01", "SKZWS":48}),
            json!({"JASMC":"102", "JASLXDM":"01"}),
            json!({"JASMC":"测试专用", "JASLXDM":"01"}),
        ])
        .unwrap();
        assert_eq!(rooms.len(), 2);
        assert_eq!(rooms[0].name, "101");
        assert_eq!(rooms[0].capacity, Some(48));
        assert_eq!(rooms[1].capacity, None);
        assert!(free_rooms(&[json!({})]).is_err());
    }

    #[tokio::test]
    async fn invalid_room_window_is_rejected_before_sending() {
        let svc = services();
        let mut window = RoomWindow {
            campus: "A".into(),
            building: "B".into(),
            date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            start: 2,
            end: 1,
        };
        assert!(matches!(
            svc.academic().free_rooms(&window).await,
            Err(Error::Input("节次"))
        ));
        window.end = 3;
        window.building.clear();
        assert!(matches!(
            svc.academic().free_rooms(window).await,
            Err(Error::Input(_))
        ));
    }

    #[tokio::test]
    async fn graduate_requests_never_fall_back_to_undergraduate() {
        let svc = services().postgraduate();
        assert!(matches!(
            svc.clone()
                .policy(crate::AccessPolicy::WebVpn)
                .academic()
                .grades()
                .await,
            Err(Error::UnsupportedRoute)
        ));
        assert!(matches!(
            svc.academic().grades().term(" ").await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            svc.academic().summary().await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            svc.academic().evaluations("example").await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            svc.academic().exams().term("example").await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            svc.academic().current_term().await,
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn distinct_denominators_for_passed_numeric_and_gpa_credits() {
        let grade = |credits, score: &str, gpa, passed| Grade {
            course: String::new(),
            term: String::new(),
            code: None,
            credits: Some(credits),
            score: Some(score.into()),
            gpa,
            passed: Some(passed),
        };
        let s = Summary::calculate(&[
            grade(3., "90", Some(4.), true),
            grade(1., "50", Some(0.), false),
            grade(2., "通过", None, true),
        ]);
        assert_eq!(s.mean, Some(80.));
        assert_eq!(s.gpa, Some(3.));
        assert_eq!(s.earned_credits, 5.);
        assert_eq!(Summary::calculate(&[]).gpa, None);
    }
}
