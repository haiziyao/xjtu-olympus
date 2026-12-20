use super::*;
use chrono::{Datelike, Duration, Utc};
use std::collections::{BTreeMap, HashSet};
use std::{future::IntoFuture, pin::Pin};
#[derive(Clone, Copy, Debug)]
pub struct DateRange {
    pub(crate) start: NaiveDate,
    pub(crate) end: NaiveDate,
}
impl DateRange {
    pub fn new(start: NaiveDate, end: NaiveDate) -> Result<Self> {
        if end < start {
            return Err(Error::Input("日期范围"));
        }
        Ok(Self { start, end })
    }
    pub fn today() -> Self {
        let d = (Utc::now() + Duration::hours(8)).date_naive();
        Self { start: d, end: d }
    }
    /// 北京时间本月第一天到今天，两端均包含。
    pub fn month_to_date() -> Self {
        Self::through_month(Self::today().end)
    }
    fn through_month(today: NaiveDate) -> Self {
        Self {
            start: today.with_day(1).expect("每个月都有第一日"),
            end: today,
        }
    }
    pub fn contains(self, d: NaiveDate) -> bool {
        d >= self.start && d <= self.end
    }
}
pub(crate) fn date(s: &str) -> Result<NaiveDate> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok((t.naive_utc() + Duration::hours(8)).date());
    }
    s.get(..10)
        .unwrap_or(s)
        .parse()
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y%m%d"))
        .map_err(|_| Error::Schema("日期"))
}
pub enum Part<T> {
    NotRequested,
    Ready(T),
    Failed(Error),
}
impl<T> Part<T> {
    pub fn value(&self) -> Option<&T> {
        if let Self::Ready(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn error(&self) -> Option<&Error> {
        if let Self::Failed(e) = self {
            Some(e)
        } else {
            None
        }
    }
    fn derive<U>(&self, f: impl FnOnce(&T) -> Result<U>) -> Part<U> {
        match self {
            Self::Ready(v) => f(v).into(),
            Self::Failed(e) => Part::Failed(e.clone()),
            Self::NotRequested => Part::NotRequested,
        }
    }
    fn check_identity(&self) -> Result<()> {
        if self.error().is_some_and(Error::identity_conflict) {
            return Err(Error::Identity);
        }
        Ok(())
    }
    pub fn require(self) -> Result<T> {
        match self {
            Self::Ready(v) => Ok(v),
            Self::Failed(e) => Err(e),
            Self::NotRequested => Err(Error::Input("未选择该项")),
        }
    }
}
impl<T> From<Result<T>> for Part<T> {
    fn from(r: Result<T>) -> Self {
        match r {
            Ok(v) => Self::Ready(v),
            Err(e) => Self::Failed(e),
        }
    }
}
async fn selected<T>(enabled: bool, f: impl Future<Output = Result<T>>) -> Part<T> {
    if enabled {
        f.await.into()
    } else {
        Part::NotRequested
    }
}
pub struct Composite<'a>(pub(crate) &'a Services);

// 选项只记录意图。构建查询不会发请求，await 后才轮询选中的数据源。
macro_rules! query {
    ($name:ident, $output:ident, $arg:ty, $($field:ident),+) => {
        #[must_use]
        pub struct $name<'a> {
            svc: &'a Services,
            arg: $arg,
            $($field: bool),+
        }
        impl<'a> $name<'a> {
            fn new(svc: &'a Services, arg: $arg) -> Self {
                Self { svc, arg, $($field: false),+ }
            }
            $(
                pub fn $field(mut self) -> Self {
                    self.$field = true;
                    self
                }
            )+
            pub fn all(self) -> Self {
                self$(.$field())+
            }
            pub fn defaults(&self) -> bool {
                !($(self.$field)||+)
            }
        }
        impl<'a> IntoFuture for $name<'a> {
            type Output = Result<$output>;
            type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
            fn into_future(self) -> Self::IntoFuture {
                Box::pin(self.run())
            }
        }
    };
}

#[derive(Clone)]
pub struct SpaceWindow {
    pub date: NaiveDate,
    pub campus: String,
    pub building: String,
    pub start: u8,
    pub end: u8,
    pub library_area: String,
}
impl<'a> Composite<'a> {
    pub fn me(&self) -> MeQuery<'a> {
        MeQuery::new(self.0, ())
    }
    pub fn today(&self) -> ScheduleQuery<'a> {
        self.schedule(DateRange::today())
    }
    pub fn schedule(&self, range: DateRange) -> ScheduleQuery<'a> {
        ScheduleQuery::new(self.0, range)
    }
    pub fn semester(&self, term: impl Into<String>) -> SemesterQuery<'a> {
        SemesterQuery::new(self.0, term.into())
    }
    pub fn course(&self, id: u64) -> CourseQuery<'a> {
        CourseQuery::new(self.0, id)
    }
    pub fn pending(&self) -> PendingQuery<'a> {
        PendingQuery::new(self.0, ())
    }
    pub fn wallet(&self, range: DateRange) -> WalletQuery<'a> {
        WalletQuery::new(self.0, range)
    }
    pub fn spaces(&self, window: SpaceWindow) -> SpacesQuery<'a> {
        SpacesQuery::new(self.0, window)
    }
    pub fn inbox(&self) -> InboxQuery<'a> {
        InboxQuery::new(self.0, vec![Channel::Dean])
    }
}
/// 只用 LMS 的学年学期前缀判定归属，无法可靠判定的课程单独计数。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TermCourseCount {
    pub matched: usize,
    pub unclassified: usize,
}
fn count_courses(term: &str, courses: &[Course]) -> Result<TermCourseCount> {
    fn prefix(code: &str) -> Option<&str> {
        let digits = code.get(..9)?;
        let year = digits.get(..4)?.parse::<u16>().ok()?;
        let next = digits.get(4..8)?.parse::<u16>().ok()?;
        (digits.bytes().all(|b| b.is_ascii_digit())
            && year + 1 == next
            && matches!(digits.as_bytes()[8], b'1'..=b'3'))
        .then_some(digits)
    }
    let code = term.replace('-', "");
    if code.len() != 9 || prefix(&code).is_none() {
        return Err(Error::Schema("当前学期代码"));
    }
    let mut seen = HashSet::new();
    let mut count = TermCourseCount::default();
    for course in courses.iter().filter(|c| seen.insert(c.id)) {
        match course.course_code.as_deref().and_then(prefix) {
            Some(t) if t == code => count.matched += 1,
            None => count.unclassified += 1,
            _ => {}
        }
    }
    Ok(count)
}
pub struct Me {
    pub student: Part<Student>,
    pub enrollment: Part<Enrollment>,
    pub term: Part<String>,
    pub summary: Part<Summary>,
    pub courses: Part<Vec<Course>>,
    /// 同时选择 term 和 courses 时计算。
    pub term_courses: Part<TermCourseCount>,
    /// 从北京时间今天起的 14 个自然日内、当前学期安排的考试场次。
    pub upcoming_exam_count: Part<usize>,
    pub evaluation_count: Part<usize>,
    pub coupon_count: Part<usize>,
    /// 北京时间本月第一天到今天的支出，单位为分。
    pub monthly_spent: Part<i64>,
    pub exams: Part<Vec<Exam>>,
    pub evaluations: Part<Vec<Value>>,
    pub balance: Part<i64>,
    pub coupons: Part<Vec<Value>>,
}
query!(
    MeQuery,
    Me,
    (),
    gpa,
    term,
    courses,
    exams,
    evaluations,
    monthly_spent,
    balance,
    coupons
);
impl MeQuery<'_> {
    pub fn academic(self) -> Self {
        self.gpa().term().courses().exams().evaluations()
    }
    pub fn life(self) -> Self {
        self.balance().monthly_spent().coupons()
    }
    async fn run(self) -> Result<Me> {
        let s = self.svc;
        let () = self.arg;
        let p = s.profile();
        let a = s.academic();
        let month = DateRange::month_to_date();
        let l = s.learning();
        let (student, enrollment) = tokio::join!(p.student(), p.enrollment());
        if student.as_ref().is_err_and(Error::identity_conflict)
            || enrollment.as_ref().is_err_and(Error::identity_conflict)
        {
            return Err(Error::Identity);
        }
        if let (Ok(st), Ok(en)) = (&student, &enrollment)
            && st.user_no != en.student_no
        {
            return Err(Error::Identity);
        }
        let (term, summary, courses, wallet) = tokio::join!(
            selected(self.term || self.exams || self.evaluations, a.term()),
            selected(self.gpa, a.summary()),
            selected(self.courses, l.courses()),
            async {
                if !(self.balance || self.monthly_spent || self.coupons) {
                    return Ok(None);
                }
                let mut q = s.composite().wallet(month);
                q.balance = self.balance;
                q.spent = self.monthly_spent;
                q.coupons = self.coupons;
                q.await.map(Some)
            }
        );
        let (balance, monthly_spent, coupons) = match wallet? {
            Some(w) => (w.balance, w.spent, w.coupons),
            None => (Part::NotRequested, Part::NotRequested, Part::NotRequested),
        };
        term.check_identity()?;
        summary.check_identity()?;
        courses.check_identity()?;
        let current = || match &term {
            Part::Ready(t) => Ok(t),
            Part::Failed(e) => Err(e.clone()),
            Part::NotRequested => Err(Error::Input("缺少学期")),
        };
        let (exams, evaluations) = tokio::join!(
            selected(self.exams, async {
                s.site().jwxt().exams(current()?).await
            }),
            selected(self.evaluations, async {
                s.site().jwxt().evaluations(current()?).await
            })
        );
        exams.check_identity()?;
        evaluations.check_identity()?;
        let term_courses = if self.courses && (self.term || self.exams || self.evaluations) {
            courses.derive(|rows| count_courses(current()?, rows))
        } else {
            Part::NotRequested
        };
        let upcoming_exam_count = exams.derive(|rows| {
            let window = DateRange::new(month.end, month.end + Duration::days(13))?;
            rows.iter().try_fold(0usize, |n, e| {
                Ok(n + usize::from(window.contains(date(&e.date)?)))
            })
        });
        Ok(Me {
            term_courses,
            upcoming_exam_count,
            monthly_spent,
            coupon_count: coupons.derive(|rows| Ok(rows.len())),
            evaluation_count: evaluations.derive(|rows| Ok(rows.len())),
            student: student.into(),
            enrollment: enrollment.into(),
            term,
            summary,
            courses,
            exams,
            evaluations,
            balance,
            coupons,
        })
    }
}
pub struct Schedule {
    pub classes: Part<Vec<Class>>,
    pub exams: Part<Vec<Exam>>,
    pub homework: Part<Vec<Todo>>,
}
query!(ScheduleQuery, Schedule, DateRange, classes, exams, homework);
fn within<T>(
    mut items: Vec<T>,
    range: DateRange,
    key: impl Fn(&T) -> Option<&str>,
) -> Result<Vec<T>> {
    let mut keep = Vec::new();
    for item in items.drain(..) {
        if let Some(raw) = key(&item)
            && range.contains(date(raw)?)
        {
            keep.push(item)
        }
    }
    Ok(keep)
}
impl ScheduleQuery<'_> {
    async fn run(self) -> Result<Schedule> {
        let s = self.svc;
        let r = self.arg;
        let d = self.defaults();
        let t = s.timetable();
        let (classes, exams, homework) = tokio::join!(
            selected(d || self.classes, t.classes(r)),
            selected(d || self.exams, async {
                within(s.academic().exams().await?, r, |x| Some(&x.date))
            }),
            selected(d || self.homework, async {
                within(s.learning().todos().await?, r, |x| x.end_time.as_deref())
            })
        );
        classes.check_identity()?;
        exams.check_identity()?;
        homework.check_identity()?;
        Ok(Schedule {
            classes,
            exams,
            homework,
        })
    }
}
pub struct Semester {
    pub term: String,
    pub grades: Part<Vec<Grade>>,
    pub summary: Option<Summary>,
    pub exams: Part<Vec<Exam>>,
    pub evaluations: Part<Vec<Value>>,
}
query!(SemesterQuery, Semester, String, grades, exams, evaluations);
impl SemesterQuery<'_> {
    async fn run(self) -> Result<Semester> {
        if self.arg.trim().is_empty() {
            return Err(Error::Input("学期"));
        }
        let a = self.svc.academic();
        let j = a.source()?;
        let t = &self.arg;
        let (grades, exams, evaluations) = tokio::join!(
            selected(self.defaults() || self.grades, j.grades(Some(t))),
            selected(self.exams, j.exams(t)),
            selected(self.evaluations, j.evaluations(t))
        );
        let summary = grades.value().map(|g| Summary::calculate(g));
        grades.check_identity()?;
        exams.check_identity()?;
        evaluations.check_identity()?;
        Ok(Semester {
            term: self.arg,
            grades,
            summary,
            exams,
            evaluations,
        })
    }
}
/// 按实际提交记录统计。查不到记录与接口失败分别为 Ready(0) 和 Failed。
pub struct HomeworkStatus {
    pub activity_id: u64,
    pub title: Option<String>,
    pub submission_count: Part<usize>,
}
fn assignments(activities: &[Value]) -> Result<Vec<(u64, Option<String>)>> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for activity in activities {
        let kind = activity["type"].as_str().ok_or(Error::Schema("活动类型"))?;
        if kind != "homework" {
            continue;
        }
        let id = activity["id"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(Error::Schema("作业编号"))?;
        if seen.insert(id) {
            out.push((id, text(&activity["title"])))
        }
    }
    Ok(out)
}
async fn assignment_statuses(lms: &Lms<'_>, activities: &[Value]) -> Result<Vec<HomeworkStatus>> {
    let profile = tokio::sync::OnceCell::new();
    load_submissions(activities, |id| lms.submissions_with_profile(id, &profile)).await
}
async fn load_submissions<F: Future<Output = Result<Vec<Value>>>>(
    activities: &[Value],
    fetch: impl Fn(u64) -> F,
) -> Result<Vec<HomeworkStatus>> {
    let jobs = assignments(activities)?;
    let mut out = Vec::with_capacity(jobs.len());
    // 每批最多两个详情请求。所有个人作业共用一次身份查询。
    for batch in jobs.chunks(2) {
        let (first, second) = tokio::join!(fetch(batch[0].0), async {
            if let Some((id, _)) = batch.get(1) {
                Some(fetch(*id).await)
            } else {
                None
            }
        });
        for ((id, title), records) in batch.iter().zip(std::iter::once(first).chain(second)) {
            let count: Part<usize> = records.map(|rows| rows.len()).into();
            count.check_identity()?;
            out.push(HomeworkStatus {
                activity_id: *id,
                title: title.clone(),
                submission_count: count,
            });
        }
    }
    Ok(out)
}
pub struct CoursePage {
    pub id: u64,
    pub activities: Part<Vec<Value>>,
    pub submissions: Part<Vec<HomeworkStatus>>,
    pub homework: Part<Vec<Todo>>,
}
query!(
    CourseQuery,
    CoursePage,
    u64,
    activities,
    homework,
    submissions
);
impl CourseQuery<'_> {
    async fn run(self) -> Result<CoursePage> {
        let id = self.arg;
        if id == 0 {
            return Err(Error::Input("LMS 课程 ID"));
        }
        let l = self.svc.site().lms();
        let d = self.defaults();
        let (activities, homework) = tokio::join!(
            selected(d || self.activities || self.submissions, l.activities(id)),
            selected(d || self.homework, async {
                Ok(self
                    .svc
                    .learning()
                    .todos()
                    .await?
                    .into_iter()
                    .filter(|t| t.course_id == Some(id))
                    .collect())
            })
        );
        activities.check_identity()?;
        homework.check_identity()?;
        let submissions = if d || self.submissions {
            match &activities {
                Part::Ready(items) => assignment_statuses(&l, items).await.into(),
                Part::Failed(e) => Part::Failed(e.clone()),
                Part::NotRequested => Part::NotRequested,
            }
        } else {
            Part::NotRequested
        };
        submissions.check_identity()?;
        Ok(CoursePage {
            id,
            submissions,
            activities: if d || self.activities {
                activities
            } else {
                Part::NotRequested
            },
            homework,
        })
    }
}
pub struct Pending {
    pub homework: Part<Vec<Todo>>,
    pub portal: Part<Vec<Value>>,
    pub evaluations: Part<Vec<Value>>,
}
query!(PendingQuery, Pending, (), homework, portal, evaluations);
impl PendingQuery<'_> {
    async fn run(self) -> Result<Pending> {
        let () = self.arg;
        let d = self.defaults();
        let s = self.svc;
        let l = s.learning();
        let p = s.portal();
        let (homework, portal, evaluations) = tokio::join!(
            selected(d || self.homework, l.todos()),
            selected(d || self.portal, p.todos(1)),
            selected(self.evaluations, async {
                s.site()
                    .jwxt()
                    .evaluations(&s.academic().term().await?)
                    .await
            })
        );
        homework.check_identity()?;
        portal.check_identity()?;
        evaluations.check_identity()?;
        Ok(Pending {
            homework,
            portal,
            evaluations,
        })
    }
}
pub struct Wallet {
    pub balance: Part<i64>,
    pub spent: Part<i64>,
    pub transactions: Part<Vec<Transaction>>,
    /// 按北京时间归类，仅列有支出的日期，单位为分。
    pub daily: Part<BTreeMap<NaiveDate, i64>>,
    pub coupons: Part<Vec<Value>>,
}
query!(
    WalletQuery,
    Wallet,
    DateRange,
    balance,
    spent,
    daily,
    transactions,
    coupons
);
fn daily_spending(items: &[Transaction]) -> Result<BTreeMap<NaiveDate, i64>> {
    let mut totals = BTreeMap::new();
    for item in items.iter().filter(|i| i.cents < 0) {
        let n = totals.entry(date(&item.time)?).or_insert(0i64);
        *n = n.checked_sub(item.cents).ok_or(Error::Schema("当日支出"))?;
    }
    Ok(totals)
}
impl WalletQuery<'_> {
    async fn run(self) -> Result<Wallet> {
        let d = self.defaults();
        let b = d || self.balance;
        let h = d || self.spent || self.daily || self.transactions;
        let c = self.svc.site().ncard();
        let f = self.svc.finance();
        let (card, coupons) = tokio::join!(
            async {
                if !(b || h) {
                    return (Part::NotRequested, Part::NotRequested);
                }
                let t = match c.token().await {
                    Ok(v) => v,
                    Err(e) => {
                        return (
                            if b {
                                Part::Failed(e.clone())
                            } else {
                                Part::NotRequested
                            },
                            if h {
                                Part::Failed(e)
                            } else {
                                Part::NotRequested
                            },
                        );
                    }
                };
                tokio::join!(
                    selected(b, c.balance_with(&t)),
                    selected(h, c.history(&t, self.arg))
                )
            },
            selected(d || self.coupons, f.coupons())
        );
        let (balance, transactions) = card;
        balance.check_identity()?;
        transactions.check_identity()?;
        coupons.check_identity()?;
        let daily = if self.daily {
            transactions.derive(|items| daily_spending(items))
        } else {
            Part::NotRequested
        };
        let spent = if d || self.spent {
            transactions.derive(|items| {
                items
                    .iter()
                    .filter(|i| i.cents < 0)
                    .try_fold(0i64, |n, i| n.checked_sub(i.cents))
                    .ok_or(Error::Schema("消费总额"))
            })
        } else {
            Part::NotRequested
        };
        Ok(Wallet {
            daily,
            balance,
            spent,
            transactions: if self.transactions {
                transactions
            } else {
                Part::NotRequested
            },
            coupons,
        })
    }
}
pub struct Spaces {
    pub rooms: Part<Vec<Value>>,
    pub seats_now: Part<Vec<String>>,
    pub buses: Part<Vec<Value>>,
}
query!(SpacesQuery, Spaces, SpaceWindow, rooms, seats, buses);
impl SpacesQuery<'_> {
    async fn run(self) -> Result<Spaces> {
        let w = &self.arg;
        let d = self.defaults();
        let sites = self.svc.site();
        let lib = sites.library();
        let bus = sites.bus();
        let (rooms, seats_now, buses) = tokio::join!(
            selected(d || self.rooms, async {
                self.svc
                    .academic()
                    .source()?
                    .rooms(&w.campus, &w.building, w.date, w.start, w.end)
                    .await
            }),
            selected(d || self.seats, lib.free_seats(&w.library_area)),
            selected(self.buses, bus.lines(w.date))
        );
        rooms.check_identity()?;
        seats_now.check_identity()?;
        buses.check_identity()?;
        Ok(Spaces {
            rooms,
            seats_now,
            buses,
        })
    }
}
pub struct Inbox {
    pub messages: Part<Vec<Value>>,
    pub notices: Vec<(Channel, Part<Vec<Notice>>)>,
}
query!(InboxQuery, Inbox, Vec<Channel>, messages, notices);
impl InboxQuery<'_> {
    pub fn channels(mut self, channels: &[Channel]) -> Self {
        self.arg.clear();
        for c in channels {
            if !self.arg.contains(c) {
                self.arg.push(*c)
            }
        }
        self.notices()
    }
    async fn run(self) -> Result<Inbox> {
        let d = self.defaults();
        let s = self.svc;
        let p = s.portal();
        let (messages, notices) =
            tokio::join!(selected(d || self.messages, p.messages(1)), async {
                let mut list = vec![];
                if d || self.notices {
                    for c in self.arg {
                        list.push((c, s.notices().latest(c).await.into()))
                    }
                }
                list
            });
        messages.check_identity()?;
        Ok(Inbox { messages, notices })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn unselected_sources_are_never_polled() {
        let skipped = selected::<Vec<u8>>(false, async { panic!("unexpected request") }).await;
        let empty = selected(true, async { Ok(Vec::<u8>::new()) }).await;
        let denied = selected::<Vec<u8>>(true, async { Err(Error::Authorization("test")) }).await;
        assert!(matches!(skipped, Part::NotRequested));
        assert!(empty.require().unwrap().is_empty());
        assert!(matches!(denied.error(), Some(Error::Authorization(_))));
    }
    #[test]
    fn deadline_is_classified_in_china_time() {
        let day = date("2026-12-21").unwrap();
        let r = DateRange::new(day, day).unwrap();
        let due = within(
            vec![
                "2026-12-20T15:59:59Z",
                "2026-12-20T16:00:00Z",
                "2026-12-21T16:00:00Z",
            ],
            r,
            |s| Some(s),
        )
        .unwrap();
        assert_eq!(due, ["2026-12-20T16:00:00Z"]);
        assert!(date("2026-02-30").is_err());
    }

    #[test]
    fn monthly_and_daily_spending_use_local_calendar_and_checked_cents() {
        let r = DateRange::through_month(date("2026-01-01").unwrap());
        assert_eq!(r.start, r.end);
        let txn = |time: &str, cents| Transaction {
            time: time.into(),
            cents,
            kind: String::new(),
            merchant: None,
        };
        let amounts = daily_spending(&[
            txn("2026-01-01T16:00:00Z", -125),
            txn("2026-01-02 09:30:00", -20),
            txn("2026-01-02 09:30:00", 90),
            txn("2026-01-03 01:00:00", 100),
        ])
        .unwrap();
        assert_eq!(
            amounts,
            BTreeMap::from([(date("2026-01-02").unwrap(), 145)])
        );
        assert!(daily_spending(&[txn("2026-01-01", i64::MIN)]).is_err());
        assert!(daily_spending(&[txn("invalid", -1)]).is_err());
    }
    #[test]
    fn course_counts_do_not_merge_unreliable_terms() {
        let course = |id, code: &str| Course {
            id,
            name: "A".into(),
            course_code: Some(code.into()),
            start_date: None,
            end_date: None,
        };
        let rows = [
            course(1, "202620271A"),
            course(1, "202620271A"),
            course(2, "202620272A"),
            course(3, "A"),
            course(4, "202620281A"),
        ];
        assert_eq!(
            count_courses("2026-2027-1", &rows).unwrap(),
            TermCourseCount {
                matched: 1,
                unclassified: 2
            }
        );
        assert!(count_courses("bad", &rows).is_err());
    }
    #[test]
    fn homework_details_are_requested_once_per_activity() {
        let activity = json!({"type":"homework","id":42,"title":"A","user_submit_count":0});
        let jobs = assignments(&[activity.clone(), json!({"type":"video"}), activity]).unwrap();
        assert_eq!(jobs, [(42, Some("A".into()))]);
        assert!(assignments(&[json!({"type":"homework"})]).is_err());
    }

    #[tokio::test]
    async fn submission_results_preserve_empty_errors_and_identity_conflicts() {
        let activities: Vec<_> = (1..=3)
            .map(|id| json!({"id":id,"type":"homework"}))
            .collect();
        let rows = load_submissions(&activities, |id| async move {
            match id {
                1 => Ok(vec![]),
                2 => Err(Error::Authorization("作业")),
                _ => Ok(vec![json!({"id":123})]),
            }
        })
        .await
        .unwrap();
        assert!(matches!(rows[0].submission_count, Part::Ready(0)));
        assert!(matches!(rows[1].submission_count, Part::Failed(_)));
        assert!(matches!(rows[2].submission_count, Part::Ready(1)));
        let conflict = load_submissions(&activities, |_| async {
            Err(Error::Request(crate::Error::IdentityMismatch))
        })
        .await;
        assert!(matches!(conflict, Err(Error::Identity)));
    }
}
