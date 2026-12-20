use super::*;
use scraper::{Html, Selector};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Dean,
    Graduate,
    Student,
    Network,
}
impl Channel {
    fn url(self) -> &'static str {
        match self {
            Self::Dean => "https://dean.xjtu.edu.cn/jxxx/jxtz2.htm",
            Self::Graduate => "https://gs.xjtu.edu.cn/tzgg/pygz.htm",
            Self::Student => "https://xsc.xjtu.edu.cn/xgdt/tzgg.htm",
            Self::Network => "https://nic.xjtu.edu.cn/xwzx/tzgg.htm",
        }
    }
}
pub struct Notices<'a>(&'a Services);
pub struct Library<'a>(&'a Services);
pub struct Bus<'a>(&'a Services);
pub struct Notice {
    pub channel: Channel,
    pub title: String,
    pub url: String,
}
impl<'a> Sites<'a> {
    pub fn notices(&self) -> Notices<'a> {
        Notices(self.0)
    }
    pub fn library(&self) -> Library<'a> {
        Library(self.0)
    }
    pub fn bus(&self) -> Bus<'a> {
        Bus(self.0)
    }
}
impl Notices<'_> {
    pub async fn latest(&self, channel: Channel) -> Result<Vec<Notice>> {
        let base = url::Url::parse(channel.url()).map_err(|_| Error::Input("频道"))?;
        let res = self.0.client().get(channel.url()).send().await?;
        if !res.status().is_success() {
            return Err(Error::Schema("公告响应"));
        }
        let doc = Html::parse_document(&res.text().await.map_err(|_| Error::Schema("公告"))?);
        let sel = Selector::parse("a[href*='info/']").map_err(|_| Error::Schema("公告链接"))?;
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for a in doc.select(&sel) {
            let Some(link) = a.attr("href").and_then(|s| base.join(s).ok()) else {
                continue;
            };
            let title = a
                .attr("title")
                .map(String::from)
                .unwrap_or_else(|| a.text().collect::<String>().trim().into());
            if link.origin() == base.origin() && !title.is_empty() && seen.insert(link.clone()) {
                out.push(Notice {
                    channel,
                    title,
                    url: link.into(),
                })
            }
        }
        if out.is_empty() {
            return Err(Error::Schema("公告列表"));
        }
        Ok(out)
    }
}
impl Bus<'_> {
    pub async fn lines(&self, date: NaiveDate) -> Result<Vec<Value>> {
        let v = self
            .0
            .client()
            .get("https://xjbus.xjtu.edu.cn/api/school/bus/line/bus4driver")
            .header("Referer", "https://xjbus.xjtu.edu.cn/h5/")
            .query(&[
                ("date", date.to_string().as_str()),
                ("lineId", ""),
                ("busLabelId", ""),
                ("keyWord", ""),
            ])
            .send_json()
            .await?;
        if v["success"] != true && v["success"] != "true" {
            return Err(Error::Schema("班线"));
        }
        rows(&v, &["data"])
    }
}
impl Library<'_> {
    /// 当前快照，不代表未来时段可预约。
    pub async fn free_seats(&self, area: &str) -> Result<Vec<String>> {
        if area.is_empty() || area.len() > 64 {
            return Err(Error::Input("图书馆区域"));
        }
        let v = self
            .0
            .client()
            .get("http://rg.lib.xjtu.edu.cn:8086/qseat")
            .query(&[("sp", area)])
            .send_json()
            .await?;
        let map = v["seat"].as_object().ok_or(Error::Schema("座位"))?;
        if map.values().any(|v| !v.is_i64()) {
            return Err(Error::Schema("座位状态"));
        }
        Ok(map
            .iter()
            .filter(|(_, s)| **s == 0)
            .map(|(id, _)| id.clone())
            .collect())
    }
}
