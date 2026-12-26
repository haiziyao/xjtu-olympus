//! 体育写入在本地准备，确认时才登录和发送。每个草稿只绑定一个账号和动作。
use super::{
    Error, Fitness, FitnessSlot, Result, Running, Services, SportsEvents, Value, Venues, session,
};
use crate::{AccessMode, AccessPolicy, session::RouteSession};
use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

/// 免测材料。photo 使用平台已上传的文件名，不读取本地文件。
/// 内容可能包含健康资料，调用方不要记录预览或表单。
pub struct FitnessExemption<'a> {
    pub free_type: &'a str,
    pub description: &'a str,
    pub photo: &'a str,
    pub item: &'a str,
    pub stype: Option<&'a str>,
}

/// 确认界面应展示对应动作及目标。场馆订单只能使用本人的订单和明细编号。
pub enum SportsPreview<'a> {
    Book(FitnessSlot<'a>),
    Cancel(FitnessSlot<'a>),
    FitnessExemption(FitnessExemption<'a>),
    Order {
        order_id: &'a str,
        details_id: &'a str,
    },
    Register {
        match_id: &'a str,
    },
    Withdraw {
        match_id: &'a str,
    },
    RunningExemption,
}

fn field(value: &str, name: &'static str) -> Result<()> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(Error::Input(name));
    }
    Ok(())
}

impl SportsPreview<'_> {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Book(slot) | Self::Cancel(slot) => slot.validate(),
            Self::Order {
                order_id,
                details_id,
            } => {
                field(order_id, "订单编号")?;
                field(details_id, "订单明细编号")
            }
            Self::Register { match_id } | Self::Withdraw { match_id } => {
                field(match_id, "赛事编号")
            }
            Self::FitnessExemption(form) => {
                field(form.free_type, "免测类型")?;
                field(form.item, "免测项目")?;
                if let Some(stype) = form.stype {
                    field(stype, "免测子类型")?;
                }
                if form.description.trim().is_empty() || form.description.contains('\0') {
                    return Err(Error::Input("免测说明"));
                }
                field(form.photo, "免测文件名")?;
                if matches!(form.photo.trim(), "." | "..") || form.photo.contains(['/', '\\', ':'])
                {
                    return Err(Error::Input("免测文件名"));
                }
                Ok(())
            }
            Self::RunningExemption => Ok(()),
        }
    }

    // 只接收业务字段，不允许调用方覆盖 school_id、本人身份或启动参数。
    fn request(&self) -> (u8, Vec<(&str, &str)>) {
        match self {
            Self::Book(slot) => (78, slot.fields().to_vec()),
            Self::Cancel(slot) => (79, slot.fields().to_vec()),
            Self::FitnessExemption(form) => {
                let mut args = vec![
                    ("free_type", form.free_type),
                    ("describe", form.description),
                    ("photo", form.photo),
                    ("item", form.item),
                ];
                if let Some(stype) = form.stype {
                    args.push(("stype", stype));
                }
                (81, args)
            }
            Self::Order {
                order_id,
                details_id,
            } => (89, vec![("order_id", order_id), ("details_id", details_id)]),
            Self::Register { match_id } => (94, vec![("match_id", match_id), ("type", "1")]),
            Self::Withdraw { match_id } => (94, vec![("match_id", match_id), ("type", "2")]),
            Self::RunningExemption => (99, vec![]),
        }
    }
}

/// 60 秒内有效。核对预览并获得明确同意后，再调用 confirm()。
/// 丢弃草稿不会发出请求。确认消耗草稿，结果不明时先查询平台状态。
///
/// ```compile_fail
/// use xjtu_login_core::service::{SportsDraft, Result};
/// async fn duplicate(draft: SportsDraft<'_>) -> Result<()> {
///     draft.confirm().await?;
///     draft.confirm().await?;
///     Ok(())
/// }
/// ```
#[must_use = "先核对 preview()，显式 confirm() 才会提交"]
pub struct SportsDraft<'a> {
    svc: Services,
    generation: Weak<RouteSession>,
    expires: Instant,
    action: SportsPreview<'a>,
}
impl<'a> SportsDraft<'a> {
    fn new(svc: &Services, action: SportsPreview<'a>) -> Result<Self> {
        if svc.policy == AccessPolicy::WebVpn {
            return Err(Error::UnsupportedRoute);
        }
        action.validate()?;
        Ok(Self {
            svc: svc.clone(),
            generation: Arc::downgrade(&svc.ctx.route(AccessMode::Direct)),
            expires: Instant::now() + Duration::from_secs(60),
            action,
        })
    }

    pub fn preview(&self) -> &SportsPreview<'a> {
        &self.action
    }

    fn check_valid(&self) -> Result<()> {
        if Instant::now() >= self.expires
            || !self
                .generation
                .ptr_eq(&Arc::downgrade(&self.svc.ctx.route(AccessMode::Direct)))
        {
            return Err(Error::DraftExpired("体育"));
        }
        Ok(())
    }

    /// 返回体育平台的 data。网络中断或成功状态无法辨认时，不自动补发。
    pub async fn confirm(self) -> Result<Value> {
        let (id, args) = self.action.request();
        session::write(&self.svc, id, &args, || self.check_valid()).await
    }
}

impl Fitness<'_> {
    /// 预览体测场次。是否允许预约以平台检查和最终提交结果为准。
    pub fn prepare_book<'a>(&self, slot: FitnessSlot<'a>) -> Result<SportsDraft<'a>> {
        SportsDraft::new(self.0, SportsPreview::Book(slot))
    }

    /// 仅用于本人的现有预约。取消可能导致该场次无法恢复。
    pub fn prepare_cancel<'a>(&self, slot: FitnessSlot<'a>) -> Result<SportsDraft<'a>> {
        SportsDraft::new(self.0, SportsPreview::Cancel(slot))
    }

    /// 先按 exemption_years() 确认当前开放的免测类型和材料要求。
    pub fn prepare_exemption<'a>(&self, form: FitnessExemption<'a>) -> Result<SportsDraft<'a>> {
        SportsDraft::new(self.0, SportsPreview::FitnessExemption(form))
    }
}
impl Venues<'_> {
    /// 体育平台的下单操作。确认前应通过本人订单详情核对场地、时间和金额。
    pub fn prepare_order<'a>(
        &self,
        order_id: &'a str,
        details_id: &'a str,
    ) -> Result<SportsDraft<'a>> {
        SportsDraft::new(
            self.0,
            SportsPreview::Order {
                order_id,
                details_id,
            },
        )
    }
}
impl SportsEvents<'_> {
    pub fn prepare_registration<'a>(&self, match_id: &'a str) -> Result<SportsDraft<'a>> {
        SportsDraft::new(self.0, SportsPreview::Register { match_id })
    }
    pub fn prepare_withdrawal<'a>(&self, match_id: &'a str) -> Result<SportsDraft<'a>> {
        SportsDraft::new(self.0, SportsPreview::Withdraw { match_id })
    }
}
impl Running<'_> {
    /// 免跑按当前体育会话申请，接口没有可指定的学期字段。
    pub fn prepare_exemption(&self) -> Result<SportsDraft<'static>> {
        SportsDraft::new(self.0, SportsPreview::RunningExemption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Account, AccountContext,
        service::registry::{self, Auth, Effect, Route},
    };

    fn service() -> Services {
        AccountContext::builder(Account::new("demo", "synthetic".into()).unwrap())
            .visitor_id("test")
            .build()
            .unwrap()
            .services()
    }

    fn slot() -> FitnessSlot<'static> {
        FitnessSlot {
            class_id: "12",
            class_time: "08:00-09:00",
            location_id: "3",
        }
    }

    fn exemption() -> FitnessExemption<'static> {
        FitnessExemption {
            free_type: "1",
            description: "测试材料",
            photo: "evidence.jpg",
            item: "1,2",
            stype: None,
        }
    }

    #[test]
    fn action_and_form_are_bound_to_the_preview() {
        let svc = service();
        let fitness = svc.sports().fitness();
        let book = fitness.prepare_book(slot()).unwrap();
        let cancel = fitness.prepare_cancel(slot()).unwrap();
        let order = svc.venues().prepare_order("22", "18").unwrap();
        let events = svc.sports().events();
        let join = events.prepare_registration("012").unwrap();
        let withdraw = events.prepare_withdrawal("012").unwrap();
        let run = svc.sports().running().prepare_exemption().unwrap();
        let exempt = fitness.prepare_exemption(exemption()).unwrap();

        let fields = vec![
            ("class_id", "12"),
            ("class_time", "08:00-09:00"),
            ("location_id", "3"),
        ];
        assert_eq!(book.preview().request(), (78, fields.clone()));
        assert_eq!(cancel.preview().request(), (79, fields));
        assert_eq!(
            order.preview().request(),
            (89, vec![("order_id", "22"), ("details_id", "18")])
        );
        assert_eq!(
            join.preview().request(),
            (94, vec![("match_id", "012"), ("type", "1")])
        );
        assert_eq!(
            withdraw.preview().request(),
            (94, vec![("match_id", "012"), ("type", "2")])
        );
        assert_eq!(run.preview().request(), (99, vec![]));
        assert_eq!(
            exempt.preview().request(),
            (
                81,
                vec![
                    ("free_type", "1"),
                    ("describe", "测试材料"),
                    ("photo", "evidence.jpg"),
                    ("item", "1,2")
                ]
            )
        );
        let typed = fitness
            .prepare_exemption(FitnessExemption {
                stype: Some("2"),
                ..exemption()
            })
            .unwrap();
        assert_eq!(typed.preview().request().1.last(), Some(&("stype", "2")));
        for draft in [book, cancel, order, join, withdraw, run, exempt] {
            let (id, _) = draft.preview().request();
            let op = registry::operation(id);
            assert_eq!(op.effect, Effect::Write);
            assert_eq!(op.route, Route::Direct);
            assert_eq!(op.auth, Auth::Sports);
            assert_eq!(op.method, reqwest::Method::POST);
            assert!(!op.allows_refresh());
            assert_ne!(id, 90);
        }
    }

    #[test]
    fn invalid_targets_and_local_paths_cannot_produce_a_draft() {
        let svc = service();
        let fitness = svc.sports().fitness();
        assert!(
            fitness
                .prepare_book(FitnessSlot {
                    class_id: "",
                    ..slot()
                })
                .is_err()
        );
        assert!(svc.venues().prepare_order("1", " ").is_err());
        assert!(svc.sports().events().prepare_withdrawal("12\n").is_err());
        for photo in [
            "/tmp/image",
            "file:///tmp/a.jpeg",
            "..",
            "C:\\image.jpg",
            "",
            "a\0b",
        ] {
            assert!(
                fitness
                    .prepare_exemption(FitnessExemption {
                        photo,
                        ..exemption()
                    })
                    .is_err()
            );
        }
        assert!(matches!(
            svc.policy(AccessPolicy::WebVpn)
                .sports()
                .running()
                .prepare_exemption(),
            Err(Error::UnsupportedRoute)
        ));
    }

    #[tokio::test]
    async fn both_timeout_and_session_reset_reject_confirmation_before_login() {
        let svc = service();
        let mut old = svc.sports().running().prepare_exemption().unwrap();
        old.expires = Instant::now();
        assert!(matches!(old.confirm().await, Err(Error::DraftExpired(_))));

        let draft = svc.sports().events().prepare_registration("1").unwrap();
        svc.ctx.clear_session(AccessMode::Direct).unwrap();
        assert!(matches!(draft.confirm().await, Err(Error::DraftExpired(_))));
    }
}
