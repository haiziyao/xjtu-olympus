use super::*;
use crate::endpoints;
use serde::Deserialize;

pub struct Lms<'a>(&'a Services);
impl<'a> Sites<'a> {
    pub fn lms(&self) -> Lms<'a> {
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
    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self
            .0
            .client()
            .get(format!("https://lms.xjtu.edu.cn/api/{path}"))
            .header("X-Requested-With", "XMLHttpRequest")
            .send_json()
            .await?)
    }
    pub async fn profile(&self) -> Result<Student> {
        let v = self
            .0
            .client()
            .get(endpoints::LMS_PROFILE)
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
            .post("https://lms.xjtu.edu.cn/api/my-courses")
            .header("X-Requested-With", "XMLHttpRequest")
            .send_json()
            .await?;
        parse(v["courses"].take(), "LMS 课程")
    }
    pub async fn todos(&self) -> Result<Vec<Todo>> {
        let list = rows(
            &self.get("todos").await?,
            &["todo_list", "todos", "list", "items", "data"],
        )?;
        list.into_iter().map(|v| parse(v, "LMS 待办")).collect()
    }
    pub async fn activities(&self, id: u64) -> Result<Vec<Value>> {
        rows(
            &self.get(&format!("courses/{id}/activities")).await?,
            &["activities"],
        )
    }
    pub async fn activity(&self, id: u64) -> Result<Value> {
        self.get(&format!("activities/{id}")).await
    }
    pub async fn storage(&self) -> Result<Value> {
        self.get("user/storage-used").await
    }
}
impl Learning<'_> {
    pub async fn courses(&self) -> Result<Vec<Course>> {
        self.0.site().lms().courses().await
    }
    pub async fn todos(&self) -> Result<Vec<Todo>> {
        let mut list = self.0.site().lms().todos().await?;
        let mut seen = std::collections::HashSet::new();
        list.retain(|t| t.kind.as_deref().is_none_or(|k| k == "homework") && seen.insert(t.id));
        Ok(list)
    }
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
        rows(
            &self
                .get(&format!("activities/{id}/{owner}/submission_list"))
                .await?,
            &["list"],
        )
    }
}
