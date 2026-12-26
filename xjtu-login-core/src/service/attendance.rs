//! 考勤与请假共用所选学籍的认证，不跨学籍重试。写入先在本地生成草稿，确认后只提交一次。
mod write;
pub use write::*;

use super::registry;
use super::{DateRange, Error, Result, Services, Value, json, required, text};
use crate::SsoSite;
use std::{future::IntoFuture, pin::Pin};

/// 采集流水与课程考勤结果。
///
/// ```no_run
/// use xjtu_login_core::service::prelude::*;
/// # async fn example(svc: &Services, range: DateRange) -> Result<()> {
/// let events = svc.attendance().events().range(range).page(2).await?;
/// let results = svc.attendance().records(range).await?;
/// let applications = svc.leave().history().page(1).await?;
/// # Ok(())
/// # }
/// ```
pub struct AttendanceRecords<'a>(&'a Services);
/// 本人请假查询与申请。服务暂未开放时返回业务错误，禁止据此推断申请或审批状态。
pub struct Leave<'a>(&'a Services);

impl Services {
    pub fn attendance(&self) -> AttendanceRecords<'_> {
        AttendanceRecords(self)
    }

    pub fn leave(&self) -> Leave<'_> {
        Leave(self)
    }
}

/// 采集事件。有效的采集事件不能代替课程的考勤结论。
#[derive(serde::Serialize)]
pub struct AttendanceEvent {
    pub id: Option<String>,
    pub place: Option<String>,
    pub time: String,
    pub valid: Option<bool>,
}

/// 保留原始节次和状态编码。未返回课程名时不按教室或教师猜测。
#[derive(serde::Serialize)]
pub struct AttendanceRecord {
    pub id: Option<String>,
    pub date: String,
    pub course: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub week: Option<String>,
    pub place: Option<String>,
    pub teacher: Option<String>,
    pub status: Option<String>,
}

/// 请假流程预览与申请支持的类别。
#[derive(Clone, Copy)]
pub enum LeaveKind {
    Personal,
    Sick,
}

impl LeaveKind {
    fn code(self) -> &'static str {
        match self {
            Self::Personal => "PERSONAL",
            Self::Sick => "SICK",
        }
    }
}

/// 服务端未提供总数时保留 None，不用当前页长度代替。
#[derive(serde::Serialize)]
pub struct AttendancePage<T> {
    pub page: u32,
    pub page_size: u32,
    pub total: Option<u64>,
    pub rows: Vec<T>,
}

impl<T> AttendancePage<T> {
    /// 仅在服务端返回总数时判断是否还有更多数据。
    pub fn has_more(&self) -> Option<bool> {
        self.total
            .map(|total| u64::from(self.page) * u64::from(self.page_size) < total)
    }
}

#[must_use = "查询需要 await 才会发起请求"]
pub struct AttendanceQuery<'a, T> {
    svc: &'a Services,
    read: Read,
    page: u32,
    parse: fn(&Value) -> Result<T>,
}

impl<'a, T> AttendanceQuery<'a, T> {
    fn new(svc: &'a Services, read: Read, parse: fn(&Value) -> Result<T>) -> Self {
        Self {
            svc,
            read,
            page: 1,
            parse,
        }
    }

    /// 页码从 1 开始，默认只取第一页。
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }
}

impl AttendanceQuery<'_, AttendanceEvent> {
    pub fn range(mut self, range: DateRange) -> Self {
        self.read = Read::Events(Some(range));
        self
    }
}

impl AttendanceQuery<'_, Value> {
    /// 请假状态编码按该学籍的服务约定传入。
    pub fn status(mut self, status: impl Into<String>) -> Self {
        self.read = Read::History(Some(status.into()));
        self
    }
}

impl<'a, T: Send + 'a> IntoFuture for AttendanceQuery<'a, T> {
    type Output = Result<AttendancePage<T>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let data = self.read.fetch(self.svc, self.page).await?;
            self.read.parse_page(&data, self.page, self.parse)
        })
    }
}

impl<'a> AttendanceRecords<'a> {
    /// 本人采集流水，可用 .range(range) 限定首尾日期。
    pub fn events(&self) -> AttendanceQuery<'a, AttendanceEvent> {
        AttendanceQuery::new(self.0, Read::Events(None), event)
    }

    /// 本人课程考勤结果，日期范围必传。
    pub fn records(&self, range: DateRange) -> AttendanceQuery<'a, AttendanceRecord> {
        AttendanceQuery::new(self.0, Read::Records(range), record)
    }
}

impl<'a> Leave<'a> {
    /// 取请假窗口。功能未开放时保留业务错误码，不推断为空窗口。
    pub async fn window(&self) -> Result<Value> {
        Read::Window.fetch(self.0, 1).await
    }

    /// 仅取审批流程，绝不提交申请。
    pub async fn preview(&self, kind: LeaveKind) -> Result<Value> {
        Read::Preview(kind).fetch(self.0, 1).await
    }

    /// 本人请假历史。不同部署的状态字段尚未统一，行保留原始对象。
    pub fn history(&self) -> AttendanceQuery<'a, Value> {
        AttendanceQuery::new(self.0, Read::History(None), |row| Ok(row.clone()))
    }
}

fn event(row: &Value) -> Result<AttendanceEvent> {
    let valid = match &row["effective"] {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        _ => return Err(Error::Schema("采集有效性")),
    };
    Ok(AttendanceEvent {
        id: text(&row["id"]),
        place: text(&row["classroomName"]),
        time: required(row, "collectTime")?,
        valid,
    })
}

fn record(row: &Value) -> Result<AttendanceRecord> {
    Ok(AttendanceRecord {
        id: text(&row["resultId"]),
        date: required(row, "attendanceDate")?,
        course: text(&row["courseName"]),
        start: text(&row["startSection"]),
        end: text(&row["endSection"]),
        week: text(&row["courseWeek"]),
        place: text(&row["classroomName"]),
        teacher: text(&row["teacherName"]),
        status: text(&row["attendanceStatus"]),
    })
}

enum Read {
    Events(Option<DateRange>),
    Records(DateRange),
    Window,
    Preview(LeaveKind),
    History(Option<String>),
}

impl Read {
    fn target(&self, graduate: bool) -> Result<(SsoSite, &'static str)> {
        let (undergrad, postgrad) = match self {
            Self::Events(_) => (26, 36),
            Self::Records(_) => (27, 37),
            Self::Window => (28, 38),
            Self::Preview(_) => (29, 39),
            Self::History(_) => (30, 40),
        };
        let (n, site) = if graduate {
            (postgrad, SsoSite::Postgraduate)
        } else {
            (undergrad, SsoSite::Undergraduate)
        };
        let url = registry::read_url(n, site.into())?;
        let target = url::Url::parse(url).map_err(|_| Error::UnsupportedRoute)?;
        if !site.accepts(&target) || registry::operation(n).method != self.method() {
            return Err(Error::UnsupportedRoute);
        }
        Ok((site, url))
    }

    fn method(&self) -> reqwest::Method {
        match self {
            Self::Window | Self::Preview(_) => reqwest::Method::GET,
            _ => reqwest::Method::POST,
        }
    }

    fn leave(&self) -> bool {
        matches!(self, Self::Window | Self::Preview(_) | Self::History(_))
    }

    fn page_size(&self) -> u32 {
        if self.leave() { 20 } else { 50 }
    }

    fn body(&self, page: u32) -> Result<Option<Value>> {
        if page == 0 || (self.leave() && page > 200) {
            return Err(Error::Input("页码"));
        }
        let mut body = json!({"pageNum": page, "pageSize": self.page_size()});
        match self {
            Self::Events(None) => body["data"] = json!({}),
            Self::Events(Some(r)) | Self::Records(r) => {
                body["data"] =
                    json!({"startDate":r.start.to_string(), "endDate":r.end.to_string()});
            }
            Self::History(Some(status)) => {
                let status = status.trim();
                if status.is_empty() || status.len() > 32 || status.chars().any(char::is_control) {
                    return Err(Error::Input("请假状态"));
                }
                body["data"] = json!({"status":status});
            }
            Self::History(None) => {}
            Self::Window | Self::Preview(_) => return Ok(None),
        }
        Ok(Some(body))
    }

    async fn fetch(&self, svc: &Services, page: u32) -> Result<Value> {
        let body = self.body(page)?;
        let (site, url) = self.target(svc.graduate)?;
        let token = svc.site_token(site).await?;
        let value = token
            .read(|client, value| {
                let mut req = client
                    .request(self.method(), url)
                    .header("X-Business-Token", value);
                if self.leave() {
                    req = req
                        .header("X-System", "WEB")
                        .header("Accept", "application/json")
                        .header(
                            "Referer",
                            site.entry_url()
                                .join("/sa/")
                                .expect("固定考勤入口")
                                .as_str(),
                        );
                }
                if let Self::Preview(kind) = self {
                    req = req.query(&[("leaveType", kind.code())]);
                }
                if let Some(body) = &body {
                    req = req.json(body);
                }
                req
            })
            .await?;
        self.data(value)
    }

    fn data(&self, mut value: Value) -> Result<Value> {
        let operation = if self.leave() { "请假" } else { "考勤" };
        let code = text(&value["code"])
            .and_then(|v| v.parse().ok())
            .ok_or(Error::Schema(operation))?;
        if code != 0 {
            return Err(Error::Business { operation, code });
        }
        let data = value["data"].take();
        if data.is_object() || data.is_array() {
            Ok(data)
        } else {
            Err(Error::Schema(operation))
        }
    }

    fn parse_page<T>(
        &self,
        data: &Value,
        page: u32,
        parse: fn(&Value) -> Result<T>,
    ) -> Result<AttendancePage<T>> {
        let rows = if self.leave() {
            data.as_array().or_else(|| {
                ["rows", "list", "records", "items", "data"]
                    .iter()
                    .find_map(|k| data[*k].as_array())
            })
        } else {
            data["rows"].as_array()
        }
        .ok_or(Error::Schema("考勤或请假列表"))?;
        let total = ["total", "totalCount", "count", "totalNum"]
            .iter()
            .find_map(|k| data.get(*k).filter(|v| !v.is_null()))
            .map(|v| {
                text(v)
                    .and_then(|v| v.parse().ok())
                    .ok_or(Error::Schema("列表总数"))
            })
            .transpose()?;
        let rows = rows
            .iter()
            .map(|row| {
                if !row.is_object() {
                    return Err(Error::Schema("考勤或请假记录"));
                }
                parse(row)
            })
            .collect::<Result<_>>()?;
        Ok(AttendancePage {
            page,
            page_size: self.page_size(),
            total,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range() -> DateRange {
        DateRange::new("2026-01-01".parse().unwrap(), "2026-01-05".parse().unwrap()).unwrap()
    }

    #[test]
    fn fixed_targets_do_not_mix_degrees_or_write() {
        for read in [
            Read::Events(None),
            Read::Records(range()),
            Read::Window,
            Read::Preview(LeaveKind::Personal),
            Read::History(None),
        ] {
            let (a, url_a) = read.target(false).unwrap();
            let (b, url_b) = read.target(true).unwrap();
            assert!(a == SsoSite::Undergraduate && b == SsoSite::Postgraduate);
            assert_eq!(
                url_a.strip_prefix("https://bk-kq.xjtu.edu.cn").unwrap(),
                url_b.strip_prefix("https://yjs-kq.xjtu.edu.cn").unwrap()
            );
            assert_eq!(
                read.method() == reqwest::Method::GET,
                read.body(1).unwrap().is_none()
            );
        }
    }

    #[test]
    fn pagination_and_optional_filters() {
        assert_eq!(
            Read::Events(None).body(2).unwrap().unwrap(),
            json!({"pageNum":2, "pageSize":50, "data":{}})
        );
        let dated = Read::Records(range()).body(1).unwrap().unwrap();
        assert_eq!(
            dated["data"],
            json!({"startDate":"2026-01-01","endDate":"2026-01-05"})
        );
        assert_eq!(Read::Events(Some(range())).body(1).unwrap().unwrap(), dated);
        assert_eq!(
            Read::History(None).body(1).unwrap().unwrap(),
            json!({"pageNum":1,"pageSize":20})
        );
        assert_eq!(
            Read::History(Some(" NEW ".into()))
                .body(2)
                .unwrap()
                .unwrap()["data"]["status"],
            "NEW"
        );
        assert_eq!(LeaveKind::Personal.code(), "PERSONAL");
        assert_eq!(LeaveKind::Sick.code(), "SICK");
    }

    #[tokio::test]
    async fn invalid_filters_fail_before_authentication() {
        use crate::{
            Account, AccountContext,
            routing::tests::{Fixture, MOCK},
        };
        let mock = Fixture::new(false).await;
        let svc = AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
            .services();
        MOCK.scope(mock.clone(), async {
            assert!(matches!(
                svc.attendance().events().range(range()).page(0).await,
                Err(Error::Input(_))
            ));
            assert!(matches!(
                svc.leave().history().page(201).await,
                Err(Error::Input(_))
            ));
            assert!(matches!(
                svc.leave().history().status("x".repeat(33)).await,
                Err(Error::Input(_))
            ));
        })
        .await;
        assert_eq!(mock.counts(), [0, 0, 0]);
    }

    #[test]
    fn unavailable_and_malformed_responses_are_not_empty_lists() {
        let read = Read::History(None);
        for code in [json!(104), json!("104")] {
            assert!(matches!(
                read.data(json!({"code":code,"data":[]})),
                Err(Error::Business { code: 104, .. })
            ));
        }
        assert!(read.data(json!({"data":[]})).is_err());
        assert!(read.data(json!({"code":0})).is_err());
        assert!(read.parse_page(&json!({}), 1, event).is_err());
        let data = read
            .data(json!({"code":"0","data":{"records":[]}}))
            .unwrap();
        let page = read.parse_page(&data, 1, event).unwrap();
        assert_eq!(page.total, None);
        assert_eq!(page.has_more(), None);
        assert!(page.rows.is_empty());
    }

    #[test]
    fn unknown_status_is_not_assumed_invalid_or_absent() {
        let read = Read::Events(None);
        let data = json!({"rows":[{"collectTime":"10:00"}, {"collectTime":"10:01","effective":false}],"total":"2"});
        let page = read.parse_page(&data, 1, event).unwrap();
        assert_eq!(page.total, Some(2));
        assert_eq!(page.has_more(), Some(false));
        assert_eq!(page.rows[0].valid, None);
        assert_eq!(page.rows[1].valid, Some(false));
        let data = json!({"rows":[{"attendanceDate":"2026-01-03","attendanceStatus":"NEW","startSection":1}]});
        let page = Read::Records(range()).parse_page(&data, 1, record).unwrap();
        assert_eq!(page.rows[0].status.as_deref(), Some("NEW"));
        assert_eq!(page.rows[0].start.as_deref(), Some("1"));
        assert!(page.rows[0].course.is_none());
        assert!(read.parse_page(&json!({"rows":[null]}), 1, event).is_err());
    }
}
