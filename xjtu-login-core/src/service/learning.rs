use super::registry::{self, Auth};
use super::*;
use serde::Deserialize;
use std::future::IntoFuture;
use std::pin::Pin;

mod media;
mod writes;
pub use media::{Attachment, Replay, ReplayVideo};
pub use writes::*;

pub(super) struct Lms<'a>(&'a Services);
impl<'a> Sites<'a> {
    pub(super) fn lms(&self) -> Lms<'a> {
        Lms(self.0)
    }
}

#[derive(Deserialize, serde::Serialize)]
pub struct Student {
    pub id: u64,
    pub name: String,
    pub user_no: String,
    pub email: Option<String>,
    pub mobile_phone: Option<String>,
    pub avatar_big_url: Option<String>,
    #[serde(skip_deserializing)]
    pub organization: Organization,
}
#[derive(Deserialize, serde::Serialize)]
pub struct Course {
    pub id: u64,
    pub name: String,
    pub course_code: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
}
#[derive(Deserialize, serde::Serialize)]
pub struct Todo {
    pub id: u64,
    pub title: String,
    #[serde(alias = "courseId")]
    pub course_id: Option<u64>,
    #[serde(alias = "courseName")]
    pub course_name: Option<String>,
    #[serde(alias = "endTime")]
    pub end_time: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}
#[derive(Default, serde::Serialize)]
pub struct Organization {
    pub department: Option<String>,
    pub grade: Option<String>,
    pub class: Option<String>,
    pub major: Option<String>,
    pub org: Option<String>,
}
impl Organization {
    fn from_lms(v: &Value) -> Self {
        let label = |k: &str| text(&v[k]["name"]).or_else(|| text(&v[k]));
        Self {
            department: label("department"),
            grade: label("grade"),
            class: label("klass"),
            major: label("program"),
            org: label("org"),
        }
    }
}
fn parse<T: serde::de::DeserializeOwned>(v: Value, where_: &'static str) -> Result<T> {
    serde_json::from_value(v).map_err(|_| Error::Schema(where_))
}
impl Lms<'_> {
    async fn get(&self, url: &str) -> Result<Value> {
        let target = url::Url::parse(url).map_err(|_| Error::Input("学堂请求地址"))?;
        registry::checked_read(Auth::Lms, &crate::Method::GET, &target)?;
        Ok(self
            .0
            .client()
            .get(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .send_json()
            .await?)
    }
    pub async fn profile(&self) -> Result<Student> {
        let v = self
            .0
            .client()
            .get(registry::read_url(44, Auth::Lms)?)
            .send_json()
            .await?;
        let organization = Organization::from_lms(&v);
        let mut p: Student = parse(v, "LMS 身份")?;
        p.organization = organization;
        if p.user_no.trim().is_empty() || p.id == 0 {
            return Err(Error::Schema("LMS 学号"));
        }
        p.user_no = p.user_no.trim().to_owned();
        self.0.ctx.check_student_number(&p.user_no)?;
        Ok(p)
    }
    pub async fn courses(&self) -> Result<Vec<Course>> {
        let mut v = self
            .0
            .client()
            .post(registry::read_url(45, Auth::Lms)?)
            .header("X-Requested-With", "XMLHttpRequest")
            .send_json()
            .await?;
        parse(v["courses"].take(), "LMS 课程")
    }
    pub async fn todos(&self) -> Result<Vec<Todo>> {
        let list = rows(
            &self.get(registry::read_url(46, Auth::Lms)?).await?,
            &["todo_list", "todos", "list", "items", "data"],
        )?;
        list.into_iter().map(|v| parse(v, "LMS 待办")).collect()
    }
    pub async fn activities(&self, id: u64) -> Result<Vec<Value>> {
        rows(&self.get(&lms_url(47, id)?).await?, &["activities"])
    }
    pub async fn activity(&self, id: u64) -> Result<Value> {
        let v = self.get(&lms_url(48, id)?).await?;
        if v["id"].as_u64() != Some(id) || v["type"].as_str().is_none_or(str::is_empty) {
            return Err(Error::Schema("学堂活动详情"));
        }
        Ok(v)
    }
    pub async fn storage(&self) -> Result<Value> {
        let v = self.get(registry::read_url(49, Auth::Lms)?).await?;
        if v["storage_used"].is_null() {
            return Err(Error::Schema("学堂空间用量"));
        }
        Ok(v)
    }
}
fn lms_url(op: u8, id: u64) -> Result<String> {
    if id == 0 {
        return Err(Error::Input("学堂编号必须为正整数"));
    }
    let key = if op == 107 { "{upload_id}" } else { "{id}" };
    Ok(registry::read_url(op, Auth::Lms)?.replace(key, &id.to_string()))
}

impl<'a> Learning<'a> {
    /// 获取当前学堂账号可访问的课程。服务端未提供分页参数。
    pub async fn courses(&self) -> Result<Vec<Course>> {
        self.0.site().lms().courses().await
    }

    /// 默认查询作业类待办。可用 `.all()` 保留全部类型，或 `.course(id)` 限定课程。
    ///
    /// ```no_run
    /// # use xjtu_login_core::service::prelude::*;
    /// # async fn example(svc: Services) -> Result<()> {
    /// let homework = svc.learning().todos().await?;
    /// let course_todos = svc.learning().todos().all().course(42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn todos(&self) -> LearningTodos<'a> {
        LearningTodos {
            svc: self.0,
            all: false,
            course: None,
        }
    }

    /// 列出指定课程下的活动，返回的活动 ID 可用于 `activity`。
    pub async fn activities(&self, course_id: u64) -> Result<Vec<Value>> {
        self.0.site().lms().activities(course_id).await
    }

    /// 读取单个活动。不会自动换取播放令牌或下载附件。
    pub async fn activity(&self, activity_id: u64) -> Result<Value> {
        self.0.site().lms().activity(activity_id).await
    }

    /// 查询个人学习空间用量，未返回容量时不推算剩余空间。
    pub async fn storage(&self) -> Result<Value> {
        self.0.site().lms().storage().await
    }

    /// 读取作业的实际提交记录，由活动确定本人或小组归属。
    pub async fn submissions(&self, activity_id: u64) -> Result<Vec<Value>> {
        self.0.site().lms().submissions(activity_id).await
    }
}

/// 学习待办查询。筛选在收到学堂列表后于本地完成。
#[must_use = "调用 .await 才会发出查询"]
pub struct LearningTodos<'a> {
    svc: &'a Services,
    all: bool,
    course: Option<u64>,
}

impl LearningTodos<'_> {
    /// 保留站点提供的所有类型，包括非作业待办。
    pub fn all(mut self) -> Self {
        self.all = true;
        self
    }

    /// 只保留属于此课程的记录，排除无课程编号的记录。
    pub fn course(mut self, id: u64) -> Self {
        self.course = Some(id);
        self
    }

    async fn run(self) -> Result<Vec<Todo>> {
        if self.course == Some(0) {
            return Err(Error::Input("学堂课程编号"));
        }
        let mut list = self.svc.site().lms().todos().await?;
        filter_todos(&mut list, self.all, self.course);
        Ok(list)
    }
}

impl<'a> IntoFuture for LearningTodos<'a> {
    type Output = Result<Vec<Todo>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

fn filter_todos(list: &mut Vec<Todo>, all: bool, course: Option<u64>) {
    let mut seen = std::collections::HashSet::new();
    list.retain(|t| {
        course.is_none_or(|id| t.course_id == Some(id))
            && (all || (t.kind.as_deref().is_none_or(|k| k == "homework") && seen.insert(t.id)))
    });
}

impl Lms<'_> {
    /// 用实际提交记录确认个人或小组作业。待办中没有这项不能证明已提交。
    pub async fn submissions(&self, id: u64) -> Result<Vec<Value>> {
        self.submissions_with_profile(id, &tokio::sync::OnceCell::new())
            .await
    }
    pub(crate) async fn submissions_with_profile(
        &self,
        id: u64,
        profile: &tokio::sync::OnceCell<Result<u64>>,
    ) -> Result<Vec<Value>> {
        let v = self.activity(id).await?;
        if v["type"] != "homework" {
            return Err(Error::Input("需要作业活动 ID"));
        }
        let owner = if v["submit_by_group"] == true {
            let group = v["group_id"]
                .as_u64()
                .or_else(|| v["data"]["group_id"].as_u64())
                .filter(|n| *n > 0)
                .ok_or(Error::Schema("作业小组"))?;
            format!("groups/{group}")
        } else {
            let student = profile
                .get_or_init(|| async { self.profile().await.map(|s| s.id) })
                .await
                .clone()?;
            format!("students/{student}")
        };
        let url = lms_url(50, id)?.replace("{owner}", &owner);
        rows(&self.get(&url).await?, &["list"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn course_filter_and_kind_are_independent() {
        let source = json!([
            {"id":1, "courseId":2, "type":"exam", "title":"A"},
            {"id":1, "course_id":2, "type":"homework", "title":"B"},
            {"id":1, "course_id":2, "type":"homework", "title":"B"},
            {"id":3, "title":"C"},
        ]);
        let mut homework = parse(source.clone(), "fixtures").unwrap();
        filter_todos(&mut homework, false, None);
        assert_eq!(
            homework.iter().map(|r| &r.title[..]).collect::<Vec<_>>(),
            ["B", "C"]
        );
        let mut course = parse(source, "fixtures").unwrap();
        filter_todos(&mut course, true, Some(2));
        assert_eq!(course.len(), 3);
        assert_eq!(course[0].title, "A");
        filter_todos(&mut course, false, Some(2));
        assert_eq!(course.len(), 1);
        assert_eq!(course[0].title, "B");
    }

    #[tokio::test]
    async fn invalid_inputs_fail_before_authentication() {
        let account = crate::Account::new("student", "example".to_owned()).unwrap();
        let ctx = AccountContext::new(account).unwrap();
        let svc = ctx.services();
        let learning = svc.learning();
        assert!(matches!(
            learning.todos().all().course(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(learning.activity(0).await, Err(Error::Input(_))));
        assert!(matches!(learning.activities(0).await, Err(Error::Input(_))));
        assert!(matches!(
            learning.submissions(0).await,
            Err(Error::Input(_))
        ));
        assert!(matches!(learning.attachment(0).await, Err(Error::Input(_))));
        assert!(matches!(learning.replay(0).await, Err(Error::Input(_))));
        assert!(matches!(
            svc.policy(crate::AccessPolicy::WebVpn)
                .learning()
                .replay(1)
                .await,
            Err(Error::UnsupportedRoute)
        ));
        assert_eq!(
            ctx.auth_state(crate::AccessMode::Direct, crate::Service::Lms),
            crate::AuthState::Uninitialized
        );
    }

    #[test]
    fn path_expansion_rejects_zero_and_retains_submission_owner_slot() {
        assert!(lms_url(47, 0).is_err());
        assert!(
            lms_url(50, 42)
                .unwrap()
                .ends_with("/42/{owner}/submission_list")
        );
        assert!(lms_url(107, 4).unwrap().ends_with("/4/blob"));
    }
}
