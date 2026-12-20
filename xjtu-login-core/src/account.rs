use thiserror::Error;
use zeroize::Zeroizing;

/// 仅供密码认证使用。密码随账号移入上下文，不提供明文读取或序列化接口。
pub struct Account {
    username: String,
    password: Zeroizing<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AccountError {
    #[error("账号不能为空")]
    EmptyUsername,
    #[error("密码不能为空")]
    EmptyPassword,
}

impl Account {
    /// 去掉账号两端的空白，密码按原样保留。
    pub fn new(username: &str, password: String) -> Result<Self, AccountError> {
        let account = Self {
            username: username.trim().to_owned(),
            password: Zeroizing::new(password),
        };
        if account.username.is_empty() {
            return Err(AccountError::EmptyUsername);
        }
        if account.password.is_empty() {
            return Err(AccountError::EmptyPassword);
        }
        Ok(account)
    }

    pub(crate) fn into_parts(self) -> (String, Zeroizing<String>) {
        (self.username, self.password)
    }

    pub fn username(&self) -> &str {
        &self.username
    }
}
