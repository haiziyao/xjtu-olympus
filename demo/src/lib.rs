//! 各示例共用的本地配置和终端交互。
mod auth;
use xjtu_login_core::AccountContext;

pub fn context() -> Result<AccountContext, Box<dyn std::error::Error>> {
    let account = auth::read_account()?;
    Ok(AccountContext::builder(account)
        .on_challenge(auth::challenge)
        .build()?)
}
