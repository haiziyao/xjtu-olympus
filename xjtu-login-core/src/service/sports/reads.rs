//! 仅处理当前体育会话下的查询。订单、场次、课程和赛事标识应从本人可见数据获得。
use super::{
    Error, Fitness, Result, Services, Sports, SportsCourses, Value, Venues, identifier, list, read,
    required, text,
};
use std::{future::IntoFuture, pin::Pin};

/// 预约资格检查、预约和取消共同使用的时段。时间按平台原值回传。
///
/// ```no_run
/// use xjtu_login_core::service::{FitnessClass, FitnessSlot, Result, Services};
/// # async fn inspect(svc: &Services, slot: FitnessSlot<'_>, test_time: &str) -> Result<()> {
/// let fitness = svc.sports().fitness();
/// let class = FitnessClass::new(slot.class_id, slot.class_time, test_time);
/// let details = fitness.class_details(class).await?;
/// let check = fitness.booking_info(slot).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Copy)]
pub struct FitnessSlot<'a> {
    pub class_id: &'a str,
    pub class_time: &'a str,
    pub location_id: &'a str,
}

impl FitnessSlot<'_> {
    pub(super) fn validate(&self) -> Result<()> {
        for (_, v) in self.fields() {
            if identifier(v)? != v {
                return Err(Error::Input("体测场次含额外空白"));
            }
        }
        Ok(())
    }
    pub(super) fn fields(&self) -> [(&str, &str); 3] {
        [
            ("class_id", self.class_id),
            ("class_time", self.class_time),
            ("location_id", self.location_id),
        ]
    }
}

/// 班级详情使用 test_time。已预约时可带上本人的预约编号。
#[derive(Clone, Copy)]
pub struct FitnessClass<'a> {
    class_id: &'a str,
    class_time: &'a str,
    test_time: &'a str,
    appointment: Option<&'a str>,
}
impl<'a> FitnessClass<'a> {
    pub fn new(class_id: &'a str, class_time: &'a str, test_time: &'a str) -> Self {
        Self {
            class_id,
            class_time,
            test_time,
            appointment: None,
        }
    }
    pub fn appointment(mut self, id: &'a str) -> Self {
        self.appointment = Some(id);
        self
    }
    fn fields(&self) -> Result<[(&str, &str); 4]> {
        Ok([
            ("class_id", identifier(self.class_id)?),
            ("class_time", identifier(self.class_time)?),
            ("test_time", identifier(self.test_time)?),
            (
                "appoint_id",
                self.appointment.map(identifier).transpose()?.unwrap_or(""),
            ),
        ])
    }
}

fn check_identity(svc: &Services, data: &Value) -> Result<()> {
    if let Some(number) = text(&data["student_num"]) {
        svc.ctx.check_student_number(&number)?;
    }
    Ok(())
}

fn ensure_id(data: &Value, key: &'static str, expected: &str) -> Result<()> {
    if data.get(key).is_some() && text(&data[key]).as_deref() != Some(expected) {
        return Err(Error::Schema(key));
    }
    Ok(())
}

// 预约相关接口有直接响应和 status/data 两种外形。禁止将失败状态当作可预约。
fn payload(mut raw: Value, operation: &'static str, require_status: bool) -> Result<Value> {
    if !require_status && raw.get("status").is_none() {
        return Ok(raw);
    }
    let code = required(&raw, "status")?
        .parse::<i64>()
        .map_err(|_| Error::Schema("体育业务状态"))?;
    if code != 1 {
        return Err(Error::Business { operation, code });
    }
    if raw.get("data").is_none() && !require_status {
        return Ok(raw);
    }
    Ok(raw.get_mut("data").ok_or(Error::Schema(operation))?.take())
}

fn booking_data(svc: &Services, raw: Value, class_id: &str, check: bool) -> Result<Value> {
    let (operation, markers): (&str, &[_]) = if check {
        (
            "预约资格",
            &[
                "can_appoint",
                "check",
                "is_appoint",
                "appoint_status",
                "canAppoint",
                "appoint",
                "is_black",
                "check_status",
            ],
        )
    } else {
        (
            "体测班级",
            &[
                "class_id",
                "class_time",
                "class_name",
                "class_info",
                "appoint_info",
                "test_time",
                "class_detail",
                "classInfo",
            ],
        )
    };
    check_identity(svc, &raw)?;
    let data = payload(raw, operation, false)?;
    check_identity(svc, &data)?;
    ensure_id(&data, "class_id", class_id)?;
    if !markers.iter().any(|key| !data[*key].is_null()) {
        return Err(Error::Schema(operation));
    }
    Ok(data)
}

impl Fitness<'_> {
    /// 用当天计划中的班级、时段和测试时间查询。不会执行预约。
    pub async fn class_details(&self, class: FitnessClass<'_>) -> Result<Value> {
        let fields = class.fields()?;
        booking_data(self.0, read(self.0, 75, &fields).await?, fields[0].1, false)
    }

    /// 只读资格检查。返回平台的原始状态，查询成功不代表符合资格或已预约。
    pub async fn booking_info(&self, slot: FitnessSlot<'_>) -> Result<Value> {
        slot.validate()?;
        booking_data(
            self.0,
            read(self.0, 76, &slot.fields()).await?,
            slot.class_id,
            true,
        )
    }
}

/// 分数保留原始精度。明细与总评独立，不能用缺失的分项推算总评。
#[derive(serde::Serialize)]
pub struct SportsCourseGrade {
    pub course_id: Option<String>,
    pub name: Option<String>,
    pub total_score: Option<String>,
    pub grade: Option<String>,
    pub items: Vec<SportsScoreItem>,
}
#[derive(serde::Serialize)]
pub struct SportsScoreItem {
    pub name: Option<String>,
    pub original_score: Option<String>,
    pub weight: Option<String>,
    pub score: Option<String>,
}

fn first(row: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| text(&row[*k]))
}

fn score_item(row: &Value) -> Result<SportsScoreItem> {
    let original_score = first(row, &["origin", "original_score"]);
    let score = text(&row["score"]);
    if score.is_none() && original_score.is_none() {
        return Err(Error::Schema("体育课成绩分项"));
    }
    Ok(SportsScoreItem {
        name: text(&row["name"]),
        original_score,
        weight: text(&row["weight"]),
        score,
    })
}

fn grades(svc: &Services, mut raw: Value) -> Result<Vec<SportsCourseGrade>> {
    // 两种页面返回的 detail 分别与外层 data 或内层 data 并列。
    // 只解开已知的一层，不遍历任意嵌套对象寻找分数。
    let mut detail = raw.get_mut("detail").map(Value::take);
    let mut data = payload(raw, "体育课成绩", true)?;
    check_identity(svc, &data)?;
    if data.get("data").is_some() && data.get("detail").is_some() {
        detail = Some(data["detail"].take());
        data = data["data"].take();
    }
    let rows = match data {
        Value::Array(rows) => rows,
        Value::Object(_) => vec![data],
        _ => return Err(Error::Schema("体育课成绩")),
    };
    let shared = match detail.as_ref() {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(items)) if items.is_empty() || rows.len() == 1 => items.as_slice(),
        _ => return Err(Error::Schema("体育课成绩分项归属")),
    };
    rows.into_iter()
        .map(|row| {
            check_identity(svc, &row)?;
            let items = match &row["score_list"] {
                Value::Null => shared,
                Value::Array(items) => items,
                _ => return Err(Error::Schema("体育课成绩分项")),
            };
            let total_score = first(&row, &["total_score", "score"]);
            let grade = text(&row["grade"]);
            if total_score.is_none() && grade.is_none() && items.is_empty() {
                return Err(Error::Schema("体育课成绩未确认"));
            }
            Ok(SportsCourseGrade {
                course_id: first(&row, &["course_id", "courseId", "courseid", "id"]),
                name: first(&row, &["name", "course_name", "courseName"]),
                total_score,
                grade,
                items: items.iter().map(score_item).collect::<Result<_>>()?,
            })
        })
        .collect()
}

#[derive(serde::Serialize)]
pub struct SportsHomework {
    pub id: Option<String>,
    pub name: String,
    pub end_time: Option<String>,
    pub is_school: Option<String>,
    pub time_status: Option<String>,
}

fn homework(data: Value, course_id: &str) -> Result<Vec<SportsHomework>> {
    ensure_id(&data, "course_id", course_id)?;
    data["homework_list"]
        .as_array()
        .ok_or(Error::Schema("体育作业列表"))?
        .iter()
        .map(|row| {
            ensure_id(row, "course_id", course_id)?;
            Ok(SportsHomework {
                id: text(&row["homework_id"]),
                name: required(row, "name")?,
                end_time: text(&row["end_time"]),
                is_school: text(&row["is_school"]),
                time_status: text(&row["time_status"]),
            })
        })
        .collect()
}

impl SportsCourses<'_> {
    /// 查询当前学生体育课（tyxylp v3 加密接口）。
    pub async fn my_courses(&self) -> Result<Value> {
        super::session::read_v3(self.0, 117, &[]).await
    }

    /// 从 v3 `myCourse` 响应中提取本人体育课编号（最多 6 门）。
    fn extract_course_ids(raw: &Value) -> Vec<String> {
        let mut ids = Vec::new();
        let push_obj = |ids: &mut Vec<String>, obj: &Value| {
            if let Some(id) = first(obj, &["course_id", "courseId", "courseid", "id"])
                .filter(|s| s != "0" && !ids.contains(s))
                && ids.len() < 6
            {
                ids.push(id);
            }
        };
        let root = raw.get("data").unwrap_or(raw);
        if let Some(arr) = root.as_array() {
            for item in arr {
                push_obj(&mut ids, item);
            }
        } else if let Some(obj) = root.as_object() {
            for key in ["list", "course_list", "courses"] {
                if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                    for item in arr {
                        push_obj(&mut ids, item);
                    }
                }
            }
            if let Some(detail) = obj.get("course_detail") {
                push_obj(&mut ids, detail);
            }
            if ids.is_empty() {
                push_obj(&mut ids, root);
            }
        }
        ids
    }

    /// 查询体育课成绩。优先尝试 tyxylp v3 (`myCourse` + `getStudentGymScore`)，未出分或失败时回退旧接口 OP-82。
    pub async fn grades(&self) -> Result<Vec<SportsCourseGrade>> {
        if let Ok(courses_raw) = self.my_courses().await {
            let course_ids = Self::extract_course_ids(&courses_raw);
            let mut collected = Vec::new();
            for cid in course_ids {
                if let Ok(raw) = super::session::read_v3(self.0, 118, &[("course_id", &cid)]).await {
                    let parsed = grades(self.0, raw.clone()).or_else(|_| {
                        // v3 endpoint sometimes returns { data: { total_score, ... }, detail: [...] }
                        // or already-unwrapped { total_score, detail } without status field.
                        if raw.get("status").is_none() {
                            let mut wrapped = raw;
                            if let Some(obj) = wrapped.as_object_mut() {
                                obj.insert("status".into(), serde_json::json!(1));
                            }
                            grades(self.0, wrapped)
                        } else {
                            Err(Error::Schema("体育课成绩"))
                        }
                    });
                    if let Ok(rows) = parsed {
                        collected.extend(rows);
                    }
                }
            }
            if !collected.is_empty() {
                return Ok(collected);
            }
        }

        let student_course = self
            .student()
            .await
            .ok()
            .and_then(|s| first(&s, &["course_id", "courseId", "courseid"]));
        let raw = if let Some(cid) = student_course.as_deref().filter(|c| *c != "0") {
            read(self.0, 82, &[("course_id", cid)]).await
        } else {
            read(self.0, 82, &[]).await
        };
        match raw {
            Ok(val) => match grades(self.0, val) {
                Ok(rows) => Ok(rows),
                Err(Error::Business { .. }) => Ok(vec![]),
                Err(e) => Err(e),
            },
            Err(Error::Business { .. }) => Ok(vec![]),
            Err(Error::Request(crate::Error::Http(_, status))) if status.is_server_error() => {
                Ok(vec![])
            }
            Err(e) => Err(e),
        }
    }
    /// 请使用体育平台提供的课程编号。学堂的课程编号不通用。
    pub async fn homework(&self, course_id: &str) -> Result<Vec<SportsHomework>> {
        let id = identifier(course_id)?;
        homework(
            read(self.0, 83, &[("act", "get"), ("course_id", id)]).await?,
            id,
        )
    }
}

/// 体育场馆本人订单。与公开场地服务的订单号不通用。
#[derive(Clone, Copy)]
pub enum SportsOrder<'a> {
    Id(&'a str),
    Number(&'a str),
}
impl SportsOrder<'_> {
    fn fields(&self) -> Result<[(&'static str, &str); 2]> {
        let (id, num) = match self {
            Self::Id(id) => (identifier(id)?, ""),
            Self::Number(num) => ("", identifier(num)?),
        };
        Ok([("order_id", id), ("order_num", num)])
    }
}

fn permission(data: Value) -> Result<bool> {
    match text(&data["permission"]).as_deref() {
        Some("0") => Ok(false),
        Some("1") => Ok(true),
        _ => Err(Error::Schema("场馆扫码权限")),
    }
}

impl Venues<'_> {
    /// 仅查询本人的体育场馆订单，不触发下单或工作人员核销。
    ///
    /// ```no_run
    /// use xjtu_login_core::service::{Result, Services, SportsOrder};
    /// # async fn order(svc: &Services, number: &str) -> Result<()> {
    /// let details = svc.venues().order_details(SportsOrder::Number(number)).await?;
    /// # Ok(()) }
    /// ```
    pub async fn order_details(&self, order: SportsOrder<'_>) -> Result<Value> {
        let fields = order.fields()?;
        let data = read(self.0, 87, &fields).await?;
        for (key, expected) in fields {
            if !expected.is_empty() {
                ensure_id(&data, key, expected)?;
            }
        }
        if ![
            "order_id",
            "order_num",
            "order_info",
            "order_details",
            "details_id",
        ]
        .iter()
        .any(|key| !data[*key].is_null())
        {
            return Err(Error::Schema("体育场馆订单"));
        }
        Ok(data)
    }
    /// 查询当前账号的扫码权限。结果不授权 SDK 执行核销。
    pub async fn scan_permission(&self) -> Result<bool> {
        permission(read(self.0, 88, &[]).await?)
    }
}

/// 赛事查询。目录和本人报名列表独立分页，详情需使用真实赛事编号。
///
/// ```no_run
/// use xjtu_login_core::service::{Result, Services};
/// # async fn events(svc: &Services) -> Result<()> {
/// let events = svc.sports().events();
/// let mine = events.mine().await?;
/// let page = events.list().page(2).await?;
/// if let Some(event) = mine.first() {
///     let detail = events.detail(&event.id).await?;
/// }
/// # Ok(()) }
/// ```
pub struct SportsEvents<'a>(pub(in crate::service) &'a Services);
impl<'a> Sports<'a> {
    pub fn events(&self) -> SportsEvents<'a> {
        SportsEvents(self.0)
    }
}

#[derive(serde::Serialize)]
pub struct SportsEvent {
    pub id: String,
    pub name: Option<String>,
}

#[must_use]
pub struct SportsEventQuery<'a> {
    svc: &'a Services,
    op: u8,
    page: u32,
}
impl SportsEventQuery<'_> {
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }
}
fn event_list(data: Value) -> Result<Vec<SportsEvent>> {
    list(
        data,
        &[
            "list",
            "match_list",
            "matches",
            "records",
            "rows",
            "match",
            "data",
        ],
    )?
    .into_iter()
    .map(|row| {
        Ok(SportsEvent {
            id: required(&row, "match_id")?,
            name: first(&row, &["match_name", "name"]),
        })
    })
    .collect()
}
impl<'a> IntoFuture for SportsEventQuery<'a> {
    type Output = Result<Vec<SportsEvent>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.page == 0 {
                return Err(Error::Input("体育赛事页码"));
            }
            match read(self.svc, self.op, &[("page", &self.page.to_string())]).await {
                Ok(data) => event_list(data),
                Err(Error::Request(crate::Error::Http(_, status))) if status.as_u16() == 404 => {
                    Ok(vec![])
                }
                Err(e) => Err(e),
            }
        })
    }
}
impl<'a> SportsEvents<'a> {
    /// 体育赛事目录，默认第 1 页。历史路径返回过 404，错误直接返回，不伪装为空列表。
    pub fn list(&self) -> SportsEventQuery<'a> {
        SportsEventQuery {
            svc: self.0,
            op: 91,
            page: 1,
        }
    }
    /// 本人已报名赛事，默认第 1 页。
    pub fn mine(&self) -> SportsEventQuery<'a> {
        SportsEventQuery {
            svc: self.0,
            op: 92,
            page: 1,
        }
    }
    /// 使用本人可见的赛事列表中的比赛编号。
    pub async fn detail(&self, match_id: &str) -> Result<Value> {
        let id = identifier(match_id)?;
        let data = read(self.0, 93, &[("match_id", id)]).await?;
        ensure_id(&data, "match_id", id)?;
        if !["match_name", "match_id", "match_info"]
            .iter()
            .any(|key| !data[*key].is_null())
        {
            return Err(Error::Schema("体育赛事详情"));
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn services() -> Services {
        crate::AccountContext::builder(crate::Account::new("tester", "example".into()).unwrap())
            .visitor_id("example")
            .expected_student_number("expected")
            .build()
            .unwrap()
            .services()
    }

    #[test]
    fn unknown_or_ambiguous_grades_are_not_empty_or_zero() {
        let svc = services();
        let empty = grades(&svc, json!({"status":1,"data":[]})).unwrap();
        assert!(empty.is_empty());
        for raw in [
            json!({"status":1,"data":{"data":{},"detail":[]}}),
            json!({"status":1,"data":{},"detail":[]}),
            json!({"status":1,"data":{"total_score":null}}),
            json!({"status":1,"data":[{"grade":"A"},{"grade":"B"}],"detail":[{"score":5}]}),
            json!({"status":1,"data":{"score_list":[{"weight":1}]}}),
            json!({"status":0,"data":{"score":8}}),
        ] {
            assert!(grades(&svc, raw).is_err());
        }
        assert!(matches!(
            grades(
                &svc,
                json!({"status":1,"data":{"data":{"student_num":"foreign","score":0},"detail":[]}})
            ),
            Err(Error::Request(crate::Error::IdentityMismatch))
        ));
    }

    #[test]
    fn course_totals_details_and_identifiers_retain_original_values() {
        let svc = services();
        let row = json!({"course_id":"004","course_name":"Example","total_score":0});
        let items = json!([{"name":"A","original_score":"1.50","weight":10,"score":0}]);
        for raw in [
            json!({"status":"1","data":row,"detail":items}),
            json!({"status":1,"data":{"data":row,"detail":items}}),
            json!({"status":1,"data":[{"id":"004","score":0,"score_list":items}]}),
        ] {
            let result = grades(&svc, raw).unwrap();
            assert_eq!(result.len(), 1);
            let grade = &result[0];
            assert_eq!(grade.total_score.as_deref(), Some("0"));
            assert_eq!(grade.course_id.as_deref(), Some("004"));
            assert_eq!(grade.items[0].original_score.as_deref(), Some("1.50"));
            assert_eq!(grade.items[0].weight.as_deref(), Some("10"));
        }
        let hw = homework(
            json!({"course_id":1,"homework_list":[{"homework_id":3,"name":"Example"}]}),
            "1",
        )
        .unwrap();
        assert_eq!(hw[0].id.as_deref(), Some("3"));
        assert!(homework(json!({"course_id":2,"homework_list":[]}), "1").is_err());
        assert!(homework(json!({}), "1").is_err());
    }

    #[test]
    fn appointment_identifiers_and_preflight_are_distinct() {
        let class = FitnessClass::new("7", "morning", "08:00");
        assert_eq!(class.fields().unwrap()[3], ("appoint_id", ""));
        assert_eq!(
            class.appointment("a").fields().unwrap()[3],
            ("appoint_id", "a")
        );
        let svc = services();
        assert!(booking_data(&svc, json!({"class_id":7}), "7", false).is_ok());
        assert!(booking_data(&svc, json!({"class_id":8}), "7", false).is_err());
        assert!(booking_data(&svc, json!({"class_id":7}), "7", true).is_err());
        assert!(booking_data(&svc, json!({"status":0,"can_appoint":true}), "7", true).is_err());
        let data = booking_data(
            &svc,
            json!({"status":1,"data":{"can_appoint":false}}),
            "7",
            true,
        )
        .unwrap();
        assert_eq!(data["can_appoint"], false);
    }

    #[test]
    fn event_lists_and_order_selectors_fail_closed() {
        assert!(event_list(json!({"message":"not found"})).is_err());
        assert!(event_list(json!({"match_list":[{}]})).is_err());
        assert!(event_list(json!({"list":[]})).unwrap().is_empty());
        assert_eq!(event_list(json!([{"match_id":12}])).unwrap()[0].id, "12");
        assert_eq!(
            SportsOrder::Id("9").fields().unwrap(),
            [("order_id", "9"), ("order_num", "")]
        );
        assert_eq!(
            SportsOrder::Number("01").fields().unwrap(),
            [("order_id", ""), ("order_num", "01")]
        );
        assert!(permission(json!({"permission":"1"})).unwrap());
        assert!(!permission(json!({"permission":0})).unwrap());
        assert!(permission(json!({"permission":2})).is_err());
        assert!(permission(json!({})).is_err());
    }

    #[tokio::test]
    async fn bad_selectors_rejected_before_authentication() {
        let svc = services().policy(crate::AccessPolicy::WebVpn);
        let sports = svc.sports();
        let slot = FitnessSlot {
            class_id: "42",
            class_time: "08:00",
            location_id: "",
        };
        assert!(matches!(
            sports.fitness().booking_info(slot).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            sports
                .fitness()
                .class_details(FitnessClass::new("42", "08:00", ""))
                .await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            sports.events().list().page(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            sports.events().mine().page(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            sports.events().detail("").await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            sports.courses().homework("").await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            svc.venues().order_details(SportsOrder::Number("")).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(
            svc.venues().scan_permission().await,
            Err(Error::UnsupportedRoute)
        ));
    }
}
