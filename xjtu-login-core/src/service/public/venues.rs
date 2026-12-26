use super::{Error, NaiveDate, Result, Services, Value, get, json_body};
use crate::service::{Part, required, rows};

pub struct PublicVenues;
pub struct Venues<'a>(pub(in crate::service) &'a Services);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueProject {
    pub id: u64,
    pub name: String,
    pub address: Option<String>,
}

/// 公开余量仅供展示。可用与锁定查询独立返回，不据此直接生成订单。
pub struct Availability {
    pub available: Part<Vec<Value>>,
    pub locked: Part<Vec<Value>>,
}

impl Venues<'_> {
    pub async fn projects(&self, page: u32) -> Result<Vec<VenueProject>> {
        PublicVenues.projects(page).await
    }
    pub async fn availability(&self, project: u64, date: NaiveDate) -> Result<Availability> {
        PublicVenues.availability(project, date).await
    }
}

const REFERER: &str = "http://202.117.17.144:8080/web/index.html";
impl PublicVenues {
    /// 原站仅支持 HTTP，不发送凭据。页码从 1 开始，每页 8 条。
    pub async fn projects(&self, page: u32) -> Result<Vec<VenueProject>> {
        if page == 0 {
            return Err(Error::Input("场馆页码"));
        }
        let value = json_body(get(63)?.header("Referer", REFERER).query(&[
            ("page", page.to_string().as_str()),
            ("rows", "8"),
            ("merccode", "100001"),
            ("remark", "defaultProList"),
        ]))
        .await?;
        parse_projects(value)
    }
    pub async fn availability(&self, project: u64, date: NaiveDate) -> Result<Availability> {
        if project == 0 {
            return Err(Error::Input("场馆项目编号"));
        }
        let (available, locked) = tokio::join!(slots(64, project, date), slots(65, project, date));
        Ok(Availability {
            available: available.into(),
            locked: locked.into(),
        })
    }
}

pub(super) fn parse_projects(value: Value) -> Result<Vec<VenueProject>> {
    rows(&value, &["object", "rows", "data", "list"])?
        .into_iter()
        .map(|v| {
            let id = required(&v, "id")?
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Error::Schema("场馆项目编号"))?;
            Ok(VenueProject {
                id,
                name: required(&v, "name")?,
                address: crate::service::text(&v["address"]),
            })
        })
        .collect()
}

async fn slots(n: u8, project: u64, date: NaiveDate) -> Result<Vec<Value>> {
    let value = json_body(get(n)?.header("Referer", REFERER).query(&[
        ("s_date", date.to_string()),
        ("serviceid", project.to_string()),
    ]))
    .await?;
    let rows = value["object"]
        .as_array()
        .ok_or(Error::Schema("场地列表"))?;
    if rows
        .iter()
        .any(|r| !r["sname"].is_string() || (r["stockid"].is_null() && !r["stock"].is_object()))
    {
        return Err(Error::Schema("场地库存"));
    }
    Ok(rows.clone())
}
