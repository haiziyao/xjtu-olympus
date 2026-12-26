//! 作业和附件是两次独立确认。拒绝原始上传编号、外部 URL 和本地文件路径。
use super::{Auth, Error, Learning, Result, Services, Value, json, registry};
use crate::{AccessMode, Requester, http, session::RouteSession};
use reqwest::{Method, StatusCode};
use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use url::Url;

const UPLOAD: &str = "学堂附件上传";
const SUBMIT: &str = "学堂作业提交";
const REFERER: &str = "https://lms.xjtu.edu.cn/";
const MAX_FILE: usize = 100 * 1024 * 1024;
const MAX_FILES: usize = 10;
const MAX_TOTAL: usize = 200 * 1024 * 1024;
const LIFETIME: Duration = Duration::from_secs(60);

/// 账号和通道固定于预览。会话清理后，旧草稿和附件都不得交给新会话。
struct Scope {
    mode: AccessMode,
    route: Weak<RouteSession>,
}

impl Scope {
    async fn capture(svc: &Services) -> Result<Self> {
        let mode = svc.client().mode_for(registry::url(111)).await?;
        Ok(Self {
            mode,
            route: Arc::downgrade(&svc.ctx.route(mode)),
        })
    }

    fn client(&self, svc: &Services) -> Result<Requester> {
        let route = svc.ctx.route(self.mode);
        if !self.route.ptr_eq(&Arc::downgrade(&route)) {
            return Err(Error::DraftExpired("学堂会话"));
        }
        Ok(svc.client().bind(self.mode, &route))
    }
}

/// 只能由同一账号、通道和会话代的上传确认返回。不会暴露上传地址。
pub struct UploadedFile {
    id: u64,
    name: String,
    size: usize,
    route: Weak<RouteSession>,
}
impl UploadedFile {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn size(&self) -> usize {
        self.size
    }
}

/// 作业文本或已上传的附件。构造阶段不访问网络。
pub struct Homework {
    activity_id: u64,
    comment: String,
    files: Vec<UploadedFile>,
}
impl Homework {
    pub fn new(activity_id: u64, comment: impl Into<String>) -> Self {
        Self {
            activity_id,
            comment: comment.into(),
            files: Vec::new(),
        }
    }
    pub fn with_file(mut self, file: UploadedFile) -> Self {
        self.files.push(file);
        self
    }

    fn validate(&self, scope: &Scope) -> Result<()> {
        if !(1..=9_999_999_999).contains(&self.activity_id)
            || self.comment.chars().count() > 10_000
            || self.comment.contains('\0')
            || self.comment.trim().is_empty() && self.files.is_empty()
        {
            return Err(Error::Input("作业编号、正文或附件无效"));
        }
        if self.files.len() > MAX_FILES
            || self.files.iter().map(|f| f.size).sum::<usize>() > MAX_TOTAL
        {
            return Err(Error::Input("作业最多 10 个附件，合计不超过 200 MiB"));
        }
        if self
            .files
            .iter()
            .any(|file| !file.route.ptr_eq(&scope.route))
        {
            return Err(Error::DraftExpired("作业附件"));
        }
        Ok(())
    }

    fn payload(&self, save_only: bool, mode: &str) -> Value {
        json!({
            "comment": self.comment.trim(),
            "uploads": self.files.iter().map(|f| f.id).collect::<Vec<_>>(),
            "slides": [], "is_draft": save_only, "mode": mode,
            "other_resources": [], "uploads_in_rich_text": []
        })
    }
}

/// 向用户展示目标、操作种类、正文及全部附件。组作业额外展示小组编号。
pub struct HomeworkPreview<'a> {
    pub activity_id: u64,
    pub title: &'a str,
    pub course_id: Option<u64>,
    pub group_id: Option<u64>,
    pub save_only: bool,
    pub comment: &'a str,
    pub files: &'a [UploadedFile],
}

#[derive(PartialEq)]
struct Target {
    title: String,
    course_id: Option<u64>,
    group_id: Option<u64>,
    mode: String,
    previous_count: Option<u64>,
}
impl Target {
    fn parse(activity: &Value) -> Result<Self> {
        if activity["type"] != "homework" {
            return Err(Error::Input("需要作业活动 ID"));
        }
        if activity["is_closed"] == true && activity["is_resubmit_open"] != true {
            return Err(Error::Input("作业已关闭"));
        }
        let group_id = if activity["submit_by_group"] == true {
            Some(
                activity["group_id"]
                    .as_u64()
                    .or_else(|| activity["data"]["group_id"].as_u64())
                    .filter(|n| *n > 0)
                    .ok_or(Error::Schema("作业小组"))?,
            )
        } else {
            None
        };
        let title = activity["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::Schema("作业标题"))?;
        Ok(Self {
            title: title.to_owned(),
            course_id: activity["course_id"].as_u64(),
            group_id,
            mode: activity["data"]["mode"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("normal")
                .into(),
            previous_count: activity["user_submit_count"].as_u64(),
        })
    }
}

/// 待确认的作业操作。只有确认后才会保存到学校或提交。
#[must_use = "确认前请先展示 preview()"]
pub struct PreparedHomework {
    svc: Services,
    scope: Scope,
    target: Target,
    homework: Homework,
    save_only: bool,
    created: Instant,
}

pub struct HomeworkReceipt {
    pub activity_id: u64,
    pub submission_id: u64,
    pub saved_as_draft: bool,
}

impl PreparedHomework {
    pub fn preview(&self) -> HomeworkPreview<'_> {
        HomeworkPreview {
            activity_id: self.homework.activity_id,
            title: &self.target.title,
            course_id: self.target.course_id,
            group_id: self.target.group_id,
            save_only: self.save_only,
            comment: self.homework.comment.trim(),
            files: &self.homework.files,
        }
    }

    /// 只发送一次。结果未知时先查询 submissions，禁止自动补交。
    pub async fn confirm(self) -> Result<HomeworkReceipt> {
        let id = self.homework.activity_id;
        let client = self.scope.client(&self.svc)?;
        check_time(self.created, SUBMIT)?;
        let current = self.svc.learning().activity(id).await?;
        if self.target != Target::parse(&current)? {
            return Err(Error::DraftExpired(SUBMIT));
        }
        check_time(self.created, SUBMIT)?;
        let url = registry::url(110).replace("{activity}", &id.to_string());
        let body = self.homework.payload(self.save_only, &self.target.mode);
        let answer = post_once(client, 110, &url, &body, SUBMIT).await?;
        receipt(&answer, id, self.save_only)
    }
}

fn receipt(answer: &Value, activity_id: u64, saved_as_draft: bool) -> Result<HomeworkReceipt> {
    let row = &answer["submission"];
    let submission_id = row["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or(Error::OutcomeUnknown(SUBMIT))?;
    // 不能用请求中的意图代替服务器对作业归属和草稿状态的确认。
    if row["is_draft"].as_bool() != Some(saved_as_draft)
        || row["activity_id"].as_u64() != Some(activity_id)
    {
        return Err(Error::OutcomeUnknown(SUBMIT));
    }
    Ok(HomeworkReceipt {
        activity_id,
        submission_id,
        saved_as_draft,
    })
}

fn check_time(created: Instant, operation: &'static str) -> Result<()> {
    if created.elapsed() >= LIFETIME {
        return Err(Error::DraftExpired(operation));
    }
    Ok(())
}

impl Learning<'_> {
    /// 读取作业详情，准备将内容保存为远程草稿。此时不写入。
    pub async fn save_draft(&self, homework: Homework) -> Result<PreparedHomework> {
        self.prepare_homework(homework, true).await
    }

    /// 读取作业详情，生成待确认操作。用户核对后才能调用 confirm。
    ///
    /// ```no_run
    /// # use xjtu_login_core::service::{Homework, Services, Result};
    /// # async fn prepare(svc: Services) -> Result<()> {
    /// let pending = svc.learning().submit(Homework::new(42, "正文")).await?;
    /// let preview = pending.preview();
    /// assert!(!preview.save_only);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn submit(&self, homework: Homework) -> Result<PreparedHomework> {
        self.prepare_homework(homework, false).await
    }

    async fn prepare_homework(
        &self,
        homework: Homework,
        save_only: bool,
    ) -> Result<PreparedHomework> {
        let scope = Scope::capture(self.0).await?;
        homework.validate(&scope)?;
        let target = Target::parse(&self.activity(homework.activity_id).await?)?;
        scope.client(self.0)?;
        Ok(PreparedHomework {
            svc: self.0.clone(),
            scope,
            target,
            homework,
            save_only,
            created: Instant::now(),
        })
    }

    /// 仅接受内存字节。预览时只读本人身份，不创建上传记录。
    pub async fn prepare_upload(
        &self,
        name: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<PreparedUpload> {
        let name = name.into();
        validate_file(&name, bytes.len())?;
        let scope = Scope::capture(self.0).await?;
        self.0.profile().student().await?;
        scope.client(self.0)?;
        Ok(PreparedUpload {
            svc: self.0.clone(),
            scope,
            name,
            bytes,
            created: Instant::now(),
        })
    }
}

fn validate_file(name: &str, size: usize) -> Result<()> {
    if name.trim().is_empty()
        || matches!(name, "." | "..")
        || name.chars().count() > 200
        || name.contains(['/', '\\', '"'])
        || name.chars().any(char::is_control)
        || !(1..=MAX_FILE).contains(&size)
    {
        return Err(Error::Input("附件需使用单个文件名，大小不超过 100 MiB"));
    }
    Ok(())
}

/// 文件名与字节数先展示给用户，确认后登记并上传。不会自动提交作业或删除上传记录。
#[must_use = "请在上传前核对 preview()"]
pub struct PreparedUpload {
    svc: Services,
    scope: Scope,
    name: String,
    bytes: Vec<u8>,
    created: Instant,
}

impl PreparedUpload {
    pub fn preview(&self) -> (&str, usize) {
        (&self.name, self.bytes.len())
    }

    /// 只在媒体服务确认成功后返回可附加的文件。失败时登记可能已生效。
    pub async fn confirm(self) -> Result<UploadedFile> {
        check_time(self.created, UPLOAD)?;
        let size = self.bytes.len();
        let registration = json!({
            "name": self.name, "size": size, "parent_type": null, "parent_id": 0,
            "is_scorm": false, "is_wmpkg": false, "source": "",
            "is_marked_attachment": false, "embed_material_type": ""
        });
        let media = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .cookie_store(false)
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|_| Error::Unsupported("媒体上传客户端"))?;
        let metadata = post_once(
            self.scope.client(&self.svc)?,
            111,
            registry::url(111),
            &registration,
            UPLOAD,
        )
        .await?;
        let (id, url) = upload_url(&metadata)?;
        self.scope
            .client(&self.svc)
            .map_err(|_| Error::OutcomeUnknown(UPLOAD))?;
        let (content_type, body) = multipart(&self.name, &self.bytes);
        drop(self.bytes);
        let response = media
            .put(url)
            .header("Referer", REFERER)
            .header("Content-Type", content_type)
            .body(body)
            .send()
            .await
            .map_err(|_| Error::OutcomeUnknown(UPLOAD))?;
        media_receipt(response, id).await?;
        self.scope
            .client(&self.svc)
            .map_err(|_| Error::OutcomeUnknown(UPLOAD))?;
        Ok(UploadedFile {
            id,
            name: self.name,
            size,
            route: self.scope.route,
        })
    }
}

// 上传登记已完成，不能因媒体服务的回执不确定而补发。204 明确表示
// PUT 已完成且无响应体。带响应体时必须有可识别的成功证据。
async fn media_receipt(mut response: reqwest::Response, id: u64) -> Result<()> {
    let unknown = || Error::OutcomeUnknown(UPLOAD);
    if response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/html"))
    {
        return Err(unknown());
    }
    if response.status() == StatusCode::NO_CONTENT {
        return Ok(());
    }
    if !matches!(response.status(), StatusCode::OK | StatusCode::CREATED) {
        return Err(unknown());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unknown())? {
        if bytes.len() + chunk.len() > 64 * 1024 {
            return Err(unknown());
        }
        bytes.extend_from_slice(&chunk);
    }
    let answer: Value = serde_json::from_slice(&bytes).map_err(|_| unknown())?;
    if answer["success"] != true || answer["data"] == false {
        return Err(unknown());
    }
    for object in [&answer, &answer["data"]] {
        if object.get("success").is_some_and(|v| *v != true)
            || !object["error"].is_null()
            || !object["errors"].is_null()
            || object
                .get("code")
                .is_some_and(|v| !matches!(v.as_i64(), Some(0 | 200 | 201)))
            || object
                .get("status")
                .is_some_and(|v| !matches!(v.as_str(), Some("ok" | "success")))
        {
            return Err(unknown());
        }
        for key in ["id", "upload_id"] {
            if object.get(key).is_some_and(|v| v.as_u64() != Some(id)) {
                return Err(unknown());
            }
        }
    }
    Ok(())
}

fn upload_url(metadata: &Value) -> Result<(u64, Url)> {
    let unknown = || Error::OutcomeUnknown(UPLOAD);
    let id = metadata["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(unknown)?;
    if !metadata["storage_type"].is_null()
        && !matches!(
            metadata["storage_type"].as_str(),
            Some("MEDIA" | "LOCAL" | "")
        )
    {
        return Err(unknown());
    }
    let url = metadata["upload_url"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|url| {
            http::origin_is(url, "https://media.xjtu.edu.cn")
                && url.fragment().is_none()
                && url.path() == format!("/upload/file/{id}")
        })
        .ok_or_else(unknown)?;
    Ok((id, url))
}

fn multipart(name: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("xjtu-{:032x}", rand::random::<u128>());
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
        Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn post_once(
    client: Requester,
    id: u8,
    url: &str,
    body: &Value,
    label: &'static str,
) -> Result<Value> {
    let op = registry::operation(id);
    let target = Url::parse(url).map_err(|_| Error::Input("学堂写入地址"))?;
    if op.effect != registry::Effect::Write || !op.permits(Auth::Lms, &Method::POST, &target) {
        return Err(Error::Unsupported("学堂写操作"));
    }
    let response = client
        .post(url)
        .header("Referer", REFERER)
        .header("Accept", "application/json")
        .header("X-Requested-With", "XMLHttpRequest")
        .json(body)
        .send_once()
        .await
        .map_err(|_| Error::OutcomeUnknown(label))?;
    let status = response.status();
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(Error::Authorization(label));
    }
    if !status.is_success() {
        return Err(Error::OutcomeUnknown(label));
    }
    let value = crate::request::json_body(response)
        .await
        .map_err(|_| Error::OutcomeUnknown(label))?;
    if !value.is_object() || value["success"] == false || !value["error"].is_null() {
        return Err(Error::OutcomeUnknown(label));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Account, AccountContext};

    fn services() -> Services {
        AccountContext::builder(Account::new("student", "unused".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
            .services()
    }

    #[tokio::test]
    async fn writes_do_not_switch_routes_or_replay() {
        use crate::routing::tests::{Fixture, MOCK};
        let svc = services();
        let scope = Scope::capture(&svc).await.unwrap();
        let url = registry::url(110).replace("{activity}", "7");
        let body = Homework::new(7, "preview").payload(false, "normal");
        for (offsite, counts) in [(true, [1, 0, 0]), (false, [1, 0, 1])] {
            let mock = Fixture::new(offsite).await;
            let send = post_once(scope.client(&svc).unwrap(), 110, &url, &body, SUBMIT);
            let result = MOCK
                .scope(mock.clone(), send)
                .await
                .and_then(|value| receipt(&value, 7, false));
            assert!(matches!(result, Err(Error::OutcomeUnknown(_))));
            assert_eq!(mock.counts(), counts);
        }
    }

    #[tokio::test]
    async fn invalid_or_cross_session_files_never_reach_lms() {
        let svc = services();
        for homework in [
            Homework::new(0, "text"),
            Homework::new(7, " "),
            Homework::new(7, "bad\0"),
            Homework::new(7, "文".repeat(10001)),
        ] {
            assert!(matches!(
                svc.learning().submit(homework).await,
                Err(Error::Input(_))
            ));
        }
        let scope = Scope::capture(&svc).await.unwrap();
        let homework = Homework::new(7, "").with_file(UploadedFile {
            id: 11,
            name: "homework.pdf".into(),
            size: 148,
            route: scope.route.clone(),
        });
        assert!(homework.validate(&scope).is_ok());
        let other = Scope::capture(&services()).await.unwrap();
        assert!(homework.validate(&other).is_err());
        svc.ctx.clear_session(scope.mode).unwrap();
        assert!(matches!(scope.client(&svc), Err(Error::DraftExpired(_))));
        assert!(matches!(
            svc.learning().save_draft(homework).await,
            Err(Error::DraftExpired(_))
        ));
    }

    #[test]
    fn drafts_and_final_submission_have_distinct_intent() {
        let homework = Homework::new(7, " abc ");
        let body = homework.payload(true, "normal");
        assert_eq!(body["comment"], "abc");
        assert_eq!(body["uploads"], json!([]));
        assert_eq!(body["is_draft"], true);
        assert_eq!(homework.payload(false, "normal")["is_draft"], false);
        assert!(check_time(Instant::now() - LIFETIME, SUBMIT).is_err());
        for input in [
            json!({"type":"lesson"}),
            json!({"type":"homework","title":"A","submit_by_group":true}),
            json!({"type":"homework","title":"A","is_closed":true}),
        ] {
            assert!(Target::parse(&input).is_err());
        }
        let a = Target::parse(
            &json!({"type":"homework","title":"A","submit_by_group":true,"data":{"group_id":8}}),
        )
        .unwrap();
        assert_eq!(a.group_id, Some(8));
        assert_eq!(a.mode, "normal");
    }

    #[test]
    fn ambiguous_receipts_are_not_success() {
        for value in [
            json!({"message":"ok"}),
            json!({"submission":{"id":0}}),
            json!({"submission":{"id":9}}),
            json!({"submission":{"id":9,"is_draft":false}}),
            json!({"submission":{"id":9,"activity_id":7}}),
            json!({"submission":{"id":9,"activity_id":7,"is_draft":true}}),
            json!({"submission":{"id":9,"activity_id":8,"is_draft":false}}),
        ] {
            assert!(matches!(
                receipt(&value, 7, false),
                Err(Error::OutcomeUnknown(_))
            ));
        }
        let result = receipt(
            &json!({"submission":{"id":9,"activity_id":7,"is_draft":false}}),
            7,
            false,
        )
        .unwrap();
        assert_eq!(result.submission_id, 9);
        let draft = receipt(
            &json!({"submission":{"id":9,"activity_id":7,"is_draft":true}}),
            7,
            true,
        )
        .unwrap();
        assert!(draft.saved_as_draft);
    }

    #[tokio::test]
    async fn media_requires_a_completed_unambiguous_put() {
        fn response(status: u16, body: &str) -> reqwest::Response {
            ::http::Response::builder()
                .status(status)
                .body(body.to_owned())
                .unwrap()
                .into()
        }
        for (status, body) in [
            (200, ""),
            (200, "<html>login</html>"),
            (200, "{}"),
            (200, r#"{"success":false}"#),
            (200, r#"{"success":true,"error":"failed"}"#),
            (200, r#"{"success":true,"code":403}"#),
            (200, r#"{"success":true,"status":"failed"}"#),
            (200, r#"{"success":true,"data":{"upload_id":8}}"#),
            (200, r#"{"success":true,"data":{"success":false}}"#),
            (202, r#"{"success":true}"#),
            (500, r#"{"success":true}"#),
        ] {
            assert!(matches!(
                media_receipt(response(status, body), 7).await,
                Err(Error::OutcomeUnknown(_))
            ));
        }
        let mut html = response(200, r#"{"success":true}"#);
        html.headers_mut().insert(
            reqwest::header::CONTENT_TYPE,
            "Text/HTML; charset=utf-8".parse().unwrap(),
        );
        assert!(media_receipt(html, 7).await.is_err());
        assert!(media_receipt(response(204, ""), 7).await.is_ok());
        assert!(
            media_receipt(response(201, r#"{"success":true,"id":7}"#), 7)
                .await
                .is_ok()
        );
        assert!(
            media_receipt(response(200, &" ".repeat(65537)), 7)
                .await
                .is_err()
        );
    }

    #[test]
    fn media_target_and_file_headers_are_constrained() {
        for file in ["", "bad\nfile", "bad\"file", "a/b", "a\\b", ".."] {
            assert!(validate_file(file, 8).is_err());
        }
        assert!(validate_file("ok", 0).is_err());
        assert!(validate_file("ok", MAX_FILE + 1).is_err());
        let name = "答题.pdf";
        assert!(validate_file(name, 2).is_ok());
        let (typ, body) = multipart(name, b"ok");
        let boundary = typ.split_once("boundary=").unwrap().1;
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("name=\"file\"; filename=\"答题.pdf\""));
        assert!(body.ends_with(&format!("\r\n\r\nok\r\n--{boundary}--\r\n")));
        let parse =
            |url: &str| upload_url(&json!({"id":8,"storage_type":"MEDIA","upload_url":url}));
        assert!(parse("https://media.xjtu.edu.cn/upload/file/8?key=test").is_ok());
        for addr in [
            "http://media.xjtu.edu.cn/upload/file/8",
            "https://other.xjtu.edu.cn/upload/file/8",
            "https://media.xjtu.edu.cn/upload/file/9",
            "https://media.xjtu.edu.cn/upload/file/8#x",
            "https://example@media.xjtu.edu.cn/upload/file/8",
        ] {
            assert!(parse(addr).is_err());
        }
    }
}
