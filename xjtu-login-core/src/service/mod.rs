//! 校园服务。按业务选择方法，使用独立的匿名客户端读取公开资源。
//!
//! ```no_run
//! use xjtu_login_core::service::prelude::*;
//! # async fn overview(ctx: &AccountContext) -> Result<()> {
//! let rows = PublicServices::new().notices().latest(Channel::Dean).await?;
//! let svc = ctx.services();
//! let me = svc.profile().me().with_enrollment().await?;
//! let student = me.student.require()?;
//! let grades = svc.academic().grades().term("2025-2026-1").await?;
//! # Ok(())
//! # }
//! ```
//! 站点和组合方法仅由业务入口编排。
//! ```compile_fail
//! use xjtu_login_core::service::Services;
//! fn legacy(svc: Services) { let _ = svc.site(); }
//! ```
//! ```compile_fail
//! use xjtu_login_core::service::Services;
//! fn legacy(svc: Services) { let _ = svc.composite(); }
//! ```
//! 匿名入口在编译期排除账号操作。
//! ```compile_fail
//! use xjtu_login_core::service::PublicServices;
//! let _ = PublicServices::new().academic();
//! ```
mod academic;
mod attendance;
mod campus;
mod composite;
mod extension;
mod learning;
mod library;
mod portal;
mod public;
mod registry;
mod sports;
mod token;

use crate::{AccountContext, Requester, Value};
pub use academic::*;
pub use attendance::*;
pub use campus::*;
pub use chrono::NaiveDate;
pub use composite::*;
pub use extension::*;
pub use learning::*;
pub use library::*;
pub use portal::*;
pub use public::*;
use serde_json::json;
pub use sports::*;
use thiserror::Error;

pub mod prelude {
    pub use super::{
        Channel, DateRange, Error, FitnessClass, FitnessExemption, FitnessSlot, Homework,
        LeaveApplication, LeaveKind, NaiveDate, NaiveDateTime, Part, PublicServices,
        ReservationAction, Result, RoomWindow, Seat, Services, SportsOrder,
    };
    pub use crate::{AccessPolicy, Account, AccountContext};
}

#[derive(Debug, Error, Clone)]
pub enum Error {
    #[error("{0} 草稿已失效，请重新核对")]
    DraftExpired(&'static str),
    #[error("{0} 结果未知，先核对业务记录，禁止自动重试")]
    OutcomeUnknown(&'static str),
    #[error(transparent)]
    Reservation(#[from] ReservationError),
    #[error("{operation} 返回业务错误 {code}")]
    Business { operation: &'static str, code: i64 },
    #[error("尚未支持该数据源 {0}")]
    Unsupported(&'static str),
    #[error(transparent)]
    Account(std::sync::Arc<crate::AccountError>),
    #[error(transparent)]
    Context(std::sync::Arc<crate::ContextError>),
    #[error(transparent)]
    Request(#[from] crate::Error),
    #[error("{0} 数据缺失或格式变化")]
    Schema(&'static str),
    #[error("{0} 需要独立授权或认证失败")]
    Authorization(&'static str),
    #[error("不允许合并不同身份的数据")]
    Identity,
    #[error("无效参数：{0}")]
    Input(&'static str),
    #[error("该数据源不支持所选通道")]
    UnsupportedRoute,
}
impl Error {
    pub fn identity_conflict(&self) -> bool {
        matches!(
            self,
            Self::Identity | Self::Request(crate::Error::IdentityMismatch)
        )
    }
}
pub type Result<T> = std::result::Result<T, Error>;

impl AccountContext {
    /// 复用本账号的认证会话。实际请求在查询时发出。
    pub fn services(&self) -> Services {
        Services {
            ctx: self.clone(),
            policy: crate::AccessPolicy::Auto,
            graduate: false,
        }
    }
}
#[derive(Clone)]
pub struct Services {
    ctx: AccountContext,
    policy: crate::AccessPolicy,
    graduate: bool,
}
impl Services {
    pub fn policy(mut self, policy: crate::AccessPolicy) -> Self {
        self.policy = policy;
        self
    }
    pub fn postgraduate(mut self) -> Self {
        self.graduate = true;
        self
    }
    fn client(&self) -> Requester {
        self.ctx.requester().policy(self.policy)
    }
    fn site(&self) -> Sites<'_> {
        Sites(self)
    }
    pub fn profile(&self) -> Profile<'_> {
        Profile(self)
    }
    pub fn academic(&self) -> Academic<'_> {
        Academic(self)
    }
    pub fn learning(&self) -> Learning<'_> {
        Learning(self)
    }
    pub fn finance(&self) -> Finance<'_> {
        Finance(self)
    }
    pub fn timetable(&self) -> Timetable<'_> {
        self.site().attendance()
    }
}
struct Sites<'a>(&'a Services);
pub struct Profile<'a>(&'a Services);
pub struct Finance<'a>(&'a Services);
pub struct Learning<'a>(&'a Services);
pub struct Academic<'a>(&'a Services);
fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().into()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
fn required(v: &Value, key: &'static str) -> Result<String> {
    text(&v[key]).ok_or(Error::Schema(key))
}
fn number(v: &Value) -> Option<f64> {
    text(v)?.parse::<f64>().ok().filter(|x| x.is_finite())
}
fn rows(v: &Value, keys: &[&str]) -> Result<Vec<Value>> {
    let mut current = v;
    for _ in 0..5 {
        if let Some(a) = current.as_array() {
            return Ok(a.clone());
        }
        current = keys
            .iter()
            .find_map(|key| current.get(key).filter(|x| x.is_array() || x.is_object()))
            .ok_or(Error::Schema("列表"))?;
    }
    Err(Error::Schema("列表层级"))
}

impl From<crate::AccountError> for Error {
    fn from(e: crate::AccountError) -> Self {
        Self::Account(e.into())
    }
}
impl From<crate::ContextError> for Error {
    fn from(e: crate::ContextError) -> Self {
        Self::Context(e.into())
    }
}
