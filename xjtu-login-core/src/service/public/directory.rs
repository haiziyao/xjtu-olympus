use super::{Error, Result, Value, get, json_body};
use crate::service::text;

pub struct Directory;

impl Directory {
    /// 页码从 0 开始，每页 20 条。返回 teacherData 与 totalnum。
    pub async fn teachers(&self, name: &str, page: u32) -> Result<Value> {
        let value = json_body(
            get(59)?
                .header("Referer", "https://faculty.xjtu.edu.cn/search.jsp")
                .query(&[
                    ("pageindex", page.to_string().as_str()),
                    ("pagesize", "20"),
                    ("showlang", "zh_CN"),
                    ("profilelen", "160"),
                    ("collegeid", ""),
                    ("disciplineid", ""),
                    ("enrollid", ""),
                    ("honorid", ""),
                    ("teacherName", name.trim()),
                    ("searchDirection", ""),
                    ("py", ""),
                    ("rankid", "0"),
                    ("degreeid", "0"),
                    ("tutorType", ""),
                    ("viewmode", "8"),
                    ("viewid", "1095235"),
                    ("siteOwner", "2105667170"),
                    ("viewUniqueId", "1095235"),
                    ("ispreview", "false"),
                    ("basenum", "0"),
                    ("productType", "0"),
                    ("ellipsis", ""),
                    ("alignright", "false"),
                ]),
        )
        .await?;
        if !value["teacherData"].is_array()
            || text(&value["totalnum"])
                .and_then(|s| s.parse::<u64>().ok())
                .is_none()
        {
            return Err(Error::Schema("教师检索"));
        }
        Ok(value)
    }

    /// 仅保留仍有效的黄页分类与部门。
    pub async fn departments(&self) -> Result<Value> {
        let value = json_body(get(60)?.header("Accept", "application/json").header(
            "Referer",
            "https://workflow.xjtu.edu.cn/selectpage/page/site/yellowPage",
        ))
        .await?;
        parse_departments(value)
    }
}

pub(super) fn parse_departments(mut value: Value) -> Result<Value> {
    if value["e"] != 0 {
        return Err(Error::Schema("黄页业务码"));
    }
    let data = value.get_mut("d").ok_or(Error::Schema("黄页"))?;
    for key in ["categories", "departments"] {
        let rows = data
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .ok_or(Error::Schema("黄页列表"))?;
        rows.retain(|v| v["status"] == 1);
    }
    Ok(data.take())
}
