//! 带来源的校园数据。图书馆写操作需单独准备并确认。应用持有账号，所有请求共享同一个 AccountContext。
//!
//! 通过 `service` 特性启用。按需选择站点、领域或组合查询。
//!
//! ```no_run
//! use xjtu_login_core::service::prelude::*;
//! # async fn overview(ctx: &AccountContext) -> Result<()> {
//! let me = ctx.services().composite().me().term().balance().await?;
//! let student = me.student.require()?;
//! let balance_in_cents = me.balance.value();
//! # Ok(())
//! # }
//! ```
mod academic;
mod campus;
mod composite;
mod learning;
mod library;
pub use library::{Library, ReservationDesk};
mod public;
mod token;

use crate::{AccountContext, Requester, Value};
pub use academic::*;
pub use campus::*;
pub use chrono::NaiveDate;
pub use composite::*;
pub use learning::*;
pub use public::*;
use serde_json::json;
use thiserror::Error;

pub mod prelude {
    pub use super::{Channel, DateRange, Error, NaiveDate, Part, Result, Services, SpaceWindow};
    pub use crate::{AccessPolicy, Account, AccountContext};
}

#[derive(Debug, Error, Clone)]
pub enum Error {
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
    pub fn site(&self) -> Sites<'_> {
        Sites(self)
    }
    pub fn composite(&self) -> Composite<'_> {
        Composite(self)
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
    pub fn timetable(&self) -> Attendance<'_> {
        self.site().attendance()
    }
    pub fn portal(&self) -> Portal<'_> {
        self.site().ywtb()
    }
    pub fn notices(&self) -> Notices<'_> {
        self.site().notices()
    }
}
pub struct Sites<'a>(&'a Services);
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
