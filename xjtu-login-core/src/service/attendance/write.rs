//! 请假写入。申请、上传和变更各自单独确认，确认过程中不重放请求。
use super::{Error, Leave, LeaveKind, Result, Services, SsoSite, Value, json, registry, text};
use crate::{AccessMode, AccessPolicy, session::RouteSession};
pub use chrono::NaiveDateTime;
use chrono::Timelike;
use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

/// 起止时间按北京时间填写，精确到分钟。可选字段在生成草稿时一并校验。
pub struct LeaveApplication {
    kind: LeaveKind,
    start: NaiveDateTime,
    end: NaiveDateTime,
    reason: String,
    destination: Option<String>,
    phone: Option<String>,
    evidence: Vec<String>,
}

impl LeaveApplication {
    pub fn new(
        kind: LeaveKind,
        start: NaiveDateTime,
        end: NaiveDateTime,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            start,
            end,
            reason: reason.into(),
            destination: None,
            phone: None,
            evidence: Vec::new(),
        }
    }
    pub fn destination(mut self, destination: impl Into<String>) -> Self {
        self.destination = Some(destination.into());
        self
    }
    pub fn contact_phone(mut self, phone: impl Into<String>) -> Self {
        self.phone = Some(phone.into());
        self
    }
    /// 本人已上传的附件编号。上传操作与请假申请分别确认。
    pub fn evidence(mut self, id: impl Into<String>) -> Self {
        self.evidence.push(id.into());
        self
    }

    fn body(self) -> Result<Value> {
        if self.start >= self.end
            || [self.start, self.end]
                .iter()
                .any(|t| t.second() != 0 || t.nanosecond() != 0)
        {
            return Err(Error::Input(
                "请假起止时间须精确到分钟且结束时间晚于开始时间",
            ));
        }
        let reason = self.reason.trim();
        if reason.is_empty() || reason.chars().count() > 2000 {
            return Err(Error::Input("请假事由须为 1 至 2000 字"));
        }
        let mut body = json!({
            "leaveType": self.kind.code(),
            "startTime": self.start.format("%Y-%m-%dT%H:%M").to_string(),
            "endTime": self.end.format("%Y-%m-%dT%H:%M").to_string(),
            "reason": reason
        });
        for (key, value) in [
            ("destination", self.destination),
            ("contactPhone", self.phone),
        ] {
            if let Some(s) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if s.len() > 128 || s.chars().any(char::is_control) {
                    return Err(Error::Input("请假去向或联系电话无效"));
                }
                body[key] = json!(s);
            }
        }
        if self.evidence.len() > 9 || self.evidence.iter().any(|id| !valid_id(id)) {
            return Err(Error::Input("附件编号无效或超过 9 项"));
        }
        if !self.evidence.is_empty() {
            body["evidenceIds"] = json!(self.evidence);
        }
        Ok(body)
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// 二次确认展示的数据。申请体含个人信息，禁止写入日志。
pub enum LeavePreview {
    Apply {
        request: Value,
    },
    Upload {
        filename: String,
        mime: String,
        size: usize,
    },
    Withdraw {
        id: String,
    },
    Cancel {
        id: String,
    },
}

/// 仅业务码明确成功时返回。仅识别 `data.id` 和 `data.leaveId`，未确认的编号保持为空。
/// data 可能包含个人信息和附件引用，不要记录原始响应。
pub struct LeaveReceipt {
    pub id: Option<String>,
    pub data: Value,
}

impl LeaveReceipt {
    fn parse(mut value: Value) -> Result<Self> {
        let operation = "请假写入";
        let code = text(&value["code"])
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::OutcomeUnknown(operation))?;
        if code != 0 {
            return Err(Error::Business { operation, code });
        }
        if value["success"] == false {
            return Err(Error::OutcomeUnknown(operation));
        }
        let data = value
            .get_mut("data")
            .map(Value::take)
            .unwrap_or(Value::Null);
        let id = text(&data["id"])
            .or_else(|| text(&data["leaveId"]))
            .filter(|id| valid_id(id));
        Ok(Self { id, data })
    }
}

/// 草稿有效期 60 秒，账号会话清理后失效。预览阶段不登录、不上传、不写入。
///
/// ```compile_fail
/// use xjtu_login_core::service::{LeaveDraft, Result};
/// async fn duplicate(draft: LeaveDraft) -> Result<()> {
///     draft.confirm().await?;
///     draft.confirm().await?;
///     Ok(())
/// }
/// ```
#[must_use = "请先核对 preview()；仅 confirm() 发起写入"]
pub struct LeaveDraft {
    svc: Services,
    expires: Instant,
    sessions: Vec<(AccessMode, Weak<RouteSession>)>,
    preview: LeavePreview,
    bytes: Vec<u8>,
}

impl Leave<'_> {
    /// 仅准备本地申请。如需查看审批流程，先单独调用 preview(kind)。
    ///
    /// ```no_run
    /// use xjtu_login_core::service::{LeaveApplication, LeaveKind, NaiveDateTime, Result, Services};
    /// # fn prepare(svc: &Services, start: NaiveDateTime, end: NaiveDateTime) -> Result<()> {
    /// let form = LeaveApplication::new(LeaveKind::Personal, start, end, "个人事务");
    /// let draft = svc.leave().prepare_apply(form)?;
    /// let review = draft.preview();
    /// # Ok(())
    /// # }
    /// ```
    pub fn prepare_apply(&self, application: LeaveApplication) -> Result<LeaveDraft> {
        Ok(self.draft(
            LeavePreview::Apply {
                request: application.body()?,
            },
            Vec::new(),
        ))
    }

    /// 准备上传单个附件。filename 只接受文件名，不接受路径。大小限制 20 MiB。
    pub fn prepare_upload(&self, filename: &str, mime: &str, bytes: Vec<u8>) -> Result<LeaveDraft> {
        let filename = filename.trim();
        if filename.is_empty()
            || filename.len() > 180
            || matches!(filename, "." | "..")
            || filename.contains(['/', '\\', '"'])
            || filename.chars().any(char::is_control)
        {
            return Err(Error::Input("请假附件文件名"));
        }
        let token = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        };
        if mime.len() > 128
            || !mime
                .split_once('/')
                .is_some_and(|(kind, sub)| token(kind) && token(sub))
        {
            return Err(Error::Input("请假附件类型"));
        }
        if bytes.is_empty() || bytes.len() > 20 * 1024 * 1024 {
            return Err(Error::Input("请假附件大小"));
        }
        Ok(self.draft(
            LeavePreview::Upload {
                filename: filename.into(),
                mime: mime.into(),
                size: bytes.len(),
            },
            bytes,
        ))
    }

    /// 仅传本人历史中允许撤回的申请编号。
    pub fn prepare_withdraw(&self, id: &str) -> Result<LeaveDraft> {
        if !valid_id(id) {
            return Err(Error::Input("请假申请编号"));
        }
        Ok(self.draft(LeavePreview::Withdraw { id: id.into() }, Vec::new()))
    }

    /// 仅传本人历史中允许取消的申请编号。与撤回分属两个操作。
    pub fn prepare_cancel(&self, id: &str) -> Result<LeaveDraft> {
        if !valid_id(id) {
            return Err(Error::Input("请假申请编号"));
        }
        Ok(self.draft(LeavePreview::Cancel { id: id.into() }, Vec::new()))
    }

    fn draft(&self, preview: LeavePreview, bytes: Vec<u8>) -> LeaveDraft {
        let sessions = [AccessMode::Direct, AccessMode::WebVpn]
            .into_iter()
            .filter(|mode| {
                !matches!(
                    (self.0.policy, mode),
                    (AccessPolicy::Direct, AccessMode::WebVpn)
                        | (AccessPolicy::WebVpn, AccessMode::Direct)
                )
            })
            .map(|mode| (mode, Arc::downgrade(&self.0.ctx.route(mode))))
            .collect();
        LeaveDraft {
            svc: self.0.clone(),
            sessions,
            preview,
            bytes,
            expires: Instant::now() + Duration::from_secs(60),
        }
    }
}

impl LeaveDraft {
    pub fn preview(&self) -> &LeavePreview {
        &self.preview
    }

    fn check_session(&self) -> Result<()> {
        if Instant::now() < self.expires
            && self
                .sessions
                .iter()
                .all(|(m, g)| g.ptr_eq(&Arc::downgrade(&self.svc.ctx.route(*m))))
        {
            Ok(())
        } else {
            Err(Error::DraftExpired("请假"))
        }
    }

    fn target(&self) -> Result<(SsoSite, u8, String)> {
        let (site, base) = if self.svc.graduate {
            (SsoSite::Postgraduate, 41)
        } else {
            (SsoSite::Undergraduate, 31)
        };
        let (id, url) = match &self.preview {
            LeavePreview::Apply { .. } => (base, registry::url(base).into()),
            LeavePreview::Upload { .. } => (base + 1, registry::url(base + 1).into()),
            LeavePreview::Withdraw { id } | LeavePreview::Cancel { id } => {
                let action = if matches!(self.preview, LeavePreview::Withdraw { .. }) {
                    "withdraw"
                } else {
                    "cancel"
                };
                (
                    base + 2,
                    registry::url(base + 2)
                        .replace("{id}", id)
                        .replace("{action}", action),
                )
            }
        };
        let parsed = url::Url::parse(&url).map_err(|_| Error::UnsupportedRoute)?;
        if !site.accepts(&parsed)
            || !registry::operation(id).permits(site.into(), &reqwest::Method::POST, &parsed)
        {
            return Err(Error::UnsupportedRoute);
        }
        Ok((site, id, url))
    }

    /// 确认后提交一次。结果未知时请先核对本人历史，禁止自动重试。
    pub async fn confirm(self) -> Result<LeaveReceipt> {
        self.check_session()?;
        let (site, id, url) = self.target()?;
        let token = self.svc.site_token(site).await?;
        self.check_session()?;
        let referer = site.entry_url().join("/sa/").expect("固定请假入口");
        let response = token
            .write_once(id, |client, value| {
                let builder = client
                    .post(url)
                    .header("X-Business-Token", value)
                    .header("X-System", "WEB")
                    .header("Accept", "application/json")
                    .header("Referer", referer.as_str());
                match self.preview {
                    LeavePreview::Apply { request } => builder.json(&request),
                    LeavePreview::Withdraw { .. } | LeavePreview::Cancel { .. } => {
                        builder.json(&json!({}))
                    }
                    LeavePreview::Upload { filename, mime, .. } => {
                        let (content_type, body) = multipart(&filename, &mime, &self.bytes);
                        builder.header("Content-Type", content_type).body(body)
                    }
                }
            })
            .await?;
        LeaveReceipt::parse(response)
    }
}

fn multipart(name: &str, mime: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("xjtu-{:032x}", rand::random::<u128>());
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n").into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Account, AccountContext};

    fn context() -> AccountContext {
        AccountContext::builder(Account::new("synthetic", "unused".into()).unwrap())
            .visitor_id("offline")
            .build()
            .unwrap()
    }
    fn application() -> LeaveApplication {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        LeaveApplication::new(
            LeaveKind::Personal,
            day.and_hms_opt(8, 0, 0).unwrap(),
            day.and_hms_opt(9, 5, 0).unwrap(),
            " reason ",
        )
    }

    #[test]
    fn preview_is_the_normalized_request() {
        let svc = context().services();
        let input = application()
            .destination(" home ")
            .contact_phone(" ")
            .evidence("ev-1");
        let draft = svc.leave().prepare_apply(input).unwrap();
        let LeavePreview::Apply { request } = draft.preview() else {
            panic!()
        };
        assert_eq!(
            request,
            &json!({"leaveType":"PERSONAL", "startTime":"2026-12-25T08:00","endTime":"2026-12-25T09:05","reason":"reason","destination":"home","evidenceIds":["ev-1"]})
        );
        let mut bad = application();
        bad.end = bad.start;
        assert!(svc.leave().prepare_apply(bad).is_err());
        let mut subminute = application();
        subminute.start = subminute.start.with_second(10).unwrap();
        assert!(svc.leave().prepare_apply(subminute).is_err());
        let mut long = application();
        long.reason = "x".repeat(2001);
        assert!(svc.leave().prepare_apply(long).is_err());
        assert!(
            svc.leave()
                .prepare_apply(application().evidence("../../"))
                .is_err()
        );
    }

    #[test]
    fn fixed_post_targets_preserve_action_and_degree() {
        let svc = context().services();
        for (s, base, site) in [
            (svc.clone(), 31, SsoSite::Undergraduate),
            (svc.postgraduate(), 41, SsoSite::Postgraduate),
        ] {
            let leave = s.leave();
            let apply = leave.prepare_apply(application()).unwrap();
            let file = leave
                .prepare_upload("sample.bin", "application/octet-stream", vec![1])
                .unwrap();
            let pull = leave.prepare_withdraw("ab-25").unwrap();
            let cancel = leave.prepare_cancel("25").unwrap();
            for (draft, n, suffix) in [
                (apply, base, "/leaves"),
                (file, base + 1, "/leaves/evidence/upload"),
                (pull, base + 2, "/leaves/ab-25/withdraw"),
                (cancel, base + 2, "/leaves/25/cancel"),
            ] {
                let (source, id, url) = draft.target().unwrap();
                assert!(source == site);
                assert_eq!(id, n);
                assert!(url.ends_with(suffix));
                assert!(!registry::operation(id).allows_refresh());
            }
            for invalid in ["", "../1", "a/withdraw", "a%2Fb", "a?b", "a#b"] {
                assert!(leave.prepare_withdraw(invalid).is_err());
                assert!(leave.prepare_cancel(invalid).is_err());
            }
        }
    }

    #[test]
    fn single_file_form_and_header_validation() {
        let svc = context().services();
        let leave = svc.leave();
        for bad in ["name\r\npoison", ".", "../bad", "a\\b", "name\".txt"] {
            assert!(leave.prepare_upload(bad, "text/plain", vec![1]).is_err());
        }
        for bad in [
            "bad",
            "text/",
            "/plain",
            "text/plain\r\nx: test",
            "image/png; boundary=x",
        ] {
            assert!(leave.prepare_upload("sample", bad, vec![1]).is_err());
        }
        assert!(
            leave
                .prepare_upload("sample", "text/plain", vec![])
                .is_err()
        );
        let (header, body) = multipart("材料.pdf", "application/pdf", &[0, 0xff]);
        let boundary = header
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let mut expected=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"材料.pdf\"\r\nContent-Type: application/pdf\r\n\r\n").into_bytes();
        expected.extend_from_slice(&[0, 0xff]);
        expected.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        assert_eq!(body, expected);
    }

    #[tokio::test]
    async fn expired_drafts_fail_before_login() {
        let ctx = context();
        let svc = ctx.services();
        let mut expired = svc.leave().prepare_apply(application()).unwrap();
        expired.expires = Instant::now();
        assert!(matches!(
            expired.confirm().await,
            Err(Error::DraftExpired(_))
        ));
        let stale = svc.leave().prepare_cancel("1").unwrap();
        ctx.clear_session(AccessMode::WebVpn).unwrap();
        assert!(matches!(stale.confirm().await, Err(Error::DraftExpired(_))));
    }

    #[test]
    fn success_requires_an_unambiguous_code() {
        let receipt = LeaveReceipt::parse(json!({"code":"0","data":{"leaveId":"a-1"}})).unwrap();
        assert_eq!(receipt.id.as_deref(), Some("a-1"));
        assert!(LeaveReceipt::parse(json!({"code":0})).unwrap().id.is_none());
        for bad in [
            json!({}),
            json!({"success":true}),
            json!({"code":0,"success":false}),
        ] {
            assert!(matches!(
                LeaveReceipt::parse(bad),
                Err(Error::OutcomeUnknown(_))
            ));
        }
        assert!(matches!(
            LeaveReceipt::parse(json!({"code":104})),
            Err(Error::Business { code: 104, .. })
        ));
    }
}
