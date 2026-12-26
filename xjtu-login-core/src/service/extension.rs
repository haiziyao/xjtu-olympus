//! 基于校园服务组合的扩展。使用当前账号，不导出会话或接收自定义网络地址。
use super::{Error, Result, Services, Value, json, registry};
use std::{future::IntoFuture, pin::Pin};

/// 扩展能力入口，独立于基础业务领域。
pub struct Extension<'a>(&'a Services);

impl Services {
    /// 通过原账号访问扩展。创建入口不会发出网络请求。
    pub fn extension(&self) -> Extension<'_> {
        Extension(self)
    }
}

impl<'a> Extension<'a> {
    /// 思源学堂个人资源库，只读取云端真实目录，不解释本地虚拟移动或分片。
    pub fn drive(&self) -> Drive<'a> {
        Drive(self.0)
    }
}

pub struct Drive<'a>(&'a Services);

impl<'a> Drive<'a> {
    /// EX-001 列出单页元数据，默认根目录第 1 页，每页 50 项，按创建时间倒序。
    /// 不自动进入子目录、打开文件或下载内容。
    ///
    /// ```no_run
    /// # use xjtu_login_core::service::prelude::*;
    /// # async fn example(svc: Services) -> Result<()> {
    /// let drive = svc.extension().drive();
    /// let root = drive.list().await?;
    /// let matches = drive.list().folder(42).keyword("讲义").page_size(20).await?;
    /// let used_bytes = drive.used_storage().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn list(&self) -> DriveList<'a> {
        DriveList {
            svc: self.0,
            folder: 0,
            page: 1,
            page_size: 50,
            keyword: String::new(),
        }
    }

    /// 复用 OP-049，返回已用字节数。未报告的容量不会被当成零。
    pub async fn used_storage(&self) -> Result<u64> {
        let usage = self.0.learning().storage().await?;
        integer(&usage["storage_used"]).ok_or(Error::Schema("学堂空间用量"))
    }
}

/// 文件名与搜索词可能涉及个人信息。查询及结果均不实现 Debug。
#[must_use = "调用 .await 才会查询目录"]
pub struct DriveList<'a> {
    svc: &'a Services,
    folder: u64,
    page: u32,
    page_size: u32,
    keyword: String,
}

impl DriveList<'_> {
    /// 远端父目录编号，0 表示根目录。
    pub fn folder(mut self, id: u64) -> Self {
        self.folder = id;
        self
    }

    /// 页码从 1 开始。
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }

    /// 每页 1 至 100 条。
    pub fn page_size(mut self, size: u32) -> Self {
        self.page_size = size;
        self
    }

    /// 发送给思源学堂的检索词，去除首尾空白后最多 100 个字符。
    pub fn keyword(mut self, term: impl AsRef<str>) -> Self {
        self.keyword = term.as_ref().trim().to_owned();
        self
    }

    fn request(&self) -> Result<crate::RequestBuilder> {
        if self.page == 0 || !(1..=100).contains(&self.page_size) {
            return Err(Error::Input("网盘分页"));
        }
        if self.keyword.chars().count() > 100 || self.keyword.contains(char::is_control) {
            return Err(Error::Input("网盘检索词"));
        }
        let conditions = json!({
            "fileType": "all",
            "keyword": self.keyword,
            "parentId": self.folder,
            "sortPredicate": "created_at",
            "reverse": true,
        });
        let request = self
            .svc
            .client()
            .get(registry::DRIVE_RESOURCES)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Referer", "https://lms.xjtu.edu.cn/")
            .query(&[
                ("page", self.page.to_string()),
                ("page_size", self.page_size.to_string()),
                ("conditions", conditions.to_string()),
            ]);
        let (method, target) = request.logical_target()?;
        registry::check_drive_resources(method, target)?;
        Ok(request)
    }

    async fn run(self) -> Result<DrivePage> {
        let body = self.request()?.send_json().await?;
        parse_page(&body, self.page, self.page_size)
    }
}

impl<'a> IntoFuture for DriveList<'a> {
    type Output = Result<DrivePage>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// 思源个人目录的单页结果。未知总数保留为 None。
#[derive(serde::Serialize)]
pub struct DrivePage {
    pub page: u32,
    pub page_size: u32,
    pub total: Option<u64>,
    pub items: Vec<DriveItem>,
}

/// 仅返回必要的文件元数据。不会透传服务端签名链接或原始响应。
#[derive(serde::Serialize)]
pub struct DriveItem {
    pub id: u64,
    pub name: String,
    pub is_folder: bool,
    pub size: Option<u64>,
    pub parent_id: Option<u64>,
}

fn integer(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn optional_integer(v: &Value) -> Result<Option<u64>> {
    if v.is_null() {
        Ok(None)
    } else {
        integer(v).ok_or(Error::Schema("网盘数值")).map(Some)
    }
}

fn item(v: &Value) -> Result<DriveItem> {
    let id = integer(&v["id"])
        .filter(|&id| id != 0)
        .ok_or(Error::Schema("网盘资源编号"))?;
    let name = v["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Schema("网盘资源名"))?;
    let is_folder = match &v["is_folder"] {
        Value::Bool(b) => *b,
        Value::Null => v["type"] == "folder",
        _ => return Err(Error::Schema("网盘文件夹标记")),
    };
    Ok(DriveItem {
        id,
        name: name.into(),
        is_folder,
        size: optional_integer(&v["size"])?,
        parent_id: optional_integer(&v["parent_id"])?,
    })
}

fn parse_page(v: &Value, page: u32, page_size: u32) -> Result<DrivePage> {
    let body = v.get("data").unwrap_or(v);
    if v["success"] == false || body["success"] == false {
        return Err(Error::Schema("网盘请求被拒绝"));
    }
    let records = ["resources", "uploads", "items", "list"]
        .iter()
        .find_map(|key| body[key].as_array())
        .or_else(|| body.as_array())
        .ok_or(Error::Schema("网盘目录"))?;
    let total = body
        .get("total")
        .or_else(|| v.get("total"))
        .or_else(|| body.get("total_count"));
    Ok(DrivePage {
        page,
        page_size,
        total: total.map(optional_integer).transpose()?.flatten(),
        items: records.iter().map(item).collect::<Result<_>>()?,
    })
}

#[cfg(test)]
mod tests;
