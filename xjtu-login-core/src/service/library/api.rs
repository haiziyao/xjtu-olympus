//! Domain entry points. The JSON desk and typed drafts use the same checks
//! before preparation, immediately before submission and after the single send.
use super::super::{PublicServices, Result as ServiceResult, public};
use super::*;

/// 匿名入口只支持教材检索，不能查询或管理个人预约。
///
/// ```compile_fail
/// use xjtu_login_core::service::PublicServices;
/// let _ = PublicServices::new().library().current();
/// ```
pub struct PublicLibrary;

impl PublicServices {
    pub fn library(&self) -> PublicLibrary {
        PublicLibrary
    }
}
impl PublicLibrary {
    /// 匿名检索教材元数据，不获取阅读或下载权限。
    pub async fn textbooks(&self, keyword: &str, page: u32) -> ServiceResult<Value> {
        public::textbooks(keyword, page).await
    }
}
impl Services {
    pub fn library(&self) -> Library<'_> {
        Library(self)
    }
}

/// 楼层、区域和座号沿用查询结果，保留前导零。
#[derive(Debug, Clone, Copy)]
pub struct Seat<'a> {
    pub floor: &'a str,
    pub area: &'a str,
    pub seat: &'a str,
}
impl<'a> Seat<'a> {
    pub fn new(floor: &'a str, area: &'a str, seat: &'a str) -> Self {
        Self { floor, area, seat }
    }
}

/// 当前有效记录，不含用于变更预约的服务端标识。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub area: String,
    pub seat: String,
    pub state: String,
    pub actions: Vec<ReservationAction>,
    pub can_change: bool,
    pub unrecognized_action: bool,
}
impl From<&Ticket> for Reservation {
    fn from(t: &Ticket) -> Self {
        Self {
            area: t.area.clone(),
            seat: t.seat.clone(),
            state: t.status.clone(),
            actions: t.controls.ids.keys().copied().collect(),
            can_change: t.controls.change,
            unrecognized_action: t.controls.unreadable,
        }
    }
}
impl Reservation {
    pub(super) fn summary(&self) -> Value {
        let actions: Vec<_> = self.actions.iter().map(|op| op.key()).collect();
        json!({"area":self.area,"seat":self.seat,"state":self.state,
            "canCancel":self.actions.contains(&ReservationAction::Cancel),
            "actions":actions,"canChange":self.can_change,"unrecognizedAction":self.unrecognized_action})
    }
}

/// 供调用方在确认前向用户展示，不包含控制参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservationPreview {
    Book {
        area: String,
        seat: String,
    },
    Change {
        from: Reservation,
        area: String,
        seat: String,
    },
    Manage {
        action: ReservationAction,
        current: Reservation,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservationOutcome {
    Booked(Reservation),
    Changed(Reservation),
    Updated(ReservationAction, Reservation),
    Cancelled,
    /// 仅在回读确认原记录未改变时返回经筛选的校方提示。
    Rejected(String),
}
impl ReservationOutcome {
    pub(super) fn into_json(self) -> Value {
        match self {
            Self::Booked(t) => json!({"ticket":t.summary(),"result":"booked"}),
            Self::Changed(t) => json!({"ticket":t.summary(),"result":"changed"}),
            Self::Updated(op, t) => {
                json!({"ticket":t.summary(),"result":"refreshed","operation":op.key()})
            }
            Self::Cancelled => json!({"result":"cancelled"}),
            Self::Rejected(reason) => json!({"result":"rejected","reason":reason}),
        }
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ReservationError {
    #[error("图书馆座位操作不允许明文直连")]
    UnsupportedRoute,
    #[error("座位参数无效")]
    InvalidSeat,
    #[error("预约草稿已过期或原会话已失效")]
    Expired,
    #[error("操作结果未知，请先核对本人当前记录，不要重复提交")]
    OutcomeUnknown,
    #[error("图书馆预约检查未通过：{0}")]
    Check(&'static str),
}
impl From<&'static str> for ReservationError {
    fn from(code: &'static str) -> Self {
        match code {
            "UnsupportedRoute" => Self::UnsupportedRoute,
            "Rejected" => Self::InvalidSeat,
            "LibraryExpired" => Self::Expired,
            "LibraryUnknown" => Self::OutcomeUnknown,
            other => Self::Check(other),
        }
    }
}

/// 60 秒内有效。销毁草稿不会提交，confirm 消耗草稿，禁止自动重放。
#[must_use = "请先核对 preview()，显式 confirm() 才会提交"]
pub struct ReservationDraft {
    services: Services,
    generation: Weak<crate::session::RouteSession>,
    draft: Draft,
}
impl ReservationDraft {
    pub(super) fn new(site: &Live<'_>, action: Action) -> Self {
        Self {
            services: site.services.clone(),
            generation: site.generation.clone(),
            draft: Draft::new(0, action),
        }
    }
    pub fn preview(&self) -> ReservationPreview {
        match &self.draft.action {
            Action::Book(_, area, seat) => ReservationPreview::Book {
                area: area.clone(),
                seat: seat.clone(),
            },
            Action::Change(_, area, seat, t) => ReservationPreview::Change {
                from: t.into(),
                area: area.clone(),
                seat: seat.clone(),
            },
            Action::Manage(op, t) => ReservationPreview::Manage {
                action: *op,
                current: t.into(),
            },
        }
    }
    /// 仅在用户核对预览并明确同意后调用。回读失败时请重新查询 current。
    pub async fn confirm(self) -> std::result::Result<ReservationOutcome, ReservationError> {
        let site = Live::new(&self.services);
        if !self.generation.ptr_eq(&site.generation) {
            return Err(ReservationError::Expired);
        }
        Ok(submit(&site, self.draft).await?)
    }
}

impl Library<'_> {
    /// 与 PublicServices 共享匿名实现，不读取账号会话。
    pub async fn textbooks(&self, keyword: &str, page: u32) -> ServiceResult<Value> {
        PublicLibrary.textbooks(keyword, page).await
    }
    /// 返回当前记录。无法辨认的页面返回错误，不作为无预约处理。
    pub async fn current(&self) -> std::result::Result<Option<Reservation>, ReservationError> {
        Ok(current(&Live::new(self.0))
            .await?
            .as_ref()
            .map(Reservation::from))
    }
    /// 仅检查即时空座并创建本地草稿。
    ///
    /// ```no_run
    /// use xjtu_login_core::service::{Services, ReservationError, ReservationPreview, Seat};
    /// # async fn book(svc: &Services, ask_user: impl FnOnce(&ReservationPreview) -> bool)
    /// #     -> Result<(), ReservationError> {
    /// let seat = Seat::new("xingqing4floor", "west", "001");
    /// let draft = svc.library().prepare_booking(seat).await?;
    /// if ask_user(&draft.preview()) {
    ///     let outcome = draft.confirm().await?;
    ///     // 仅以回读后的 outcome 判断预约结果。
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn prepare_booking(
        &self,
        seat: Seat<'_>,
    ) -> std::result::Result<ReservationDraft, ReservationError> {
        self.prepare(seat, false).await
    }
    /// 核对原预约及换座权限，确认时会再次检查。
    pub async fn prepare_change(
        &self,
        seat: Seat<'_>,
    ) -> std::result::Result<ReservationDraft, ReservationError> {
        self.prepare(seat, true).await
    }
    async fn prepare(
        &self,
        seat: Seat<'_>,
        change: bool,
    ) -> std::result::Result<ReservationDraft, ReservationError> {
        let site = Live::new(self.0);
        let area = Area::new(seat.floor, seat.area)?;
        let action = Action::choose(&site, area, seat.seat, change).await?;
        Ok(ReservationDraft::new(&site, action))
    }
    /// 仅允许当前记录中明确提供的操作。
    pub async fn prepare_action(
        &self,
        action: ReservationAction,
    ) -> std::result::Result<ReservationDraft, ReservationError> {
        let site = Live::new(self.0);
        let action = Action::manage(&site, action).await?;
        Ok(ReservationDraft::new(&site, action))
    }
}
