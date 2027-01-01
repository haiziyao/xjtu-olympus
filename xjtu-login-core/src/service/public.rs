//! 匿名读取。两个入口共用独立连接池，不读取账号状态，也不会自动登录。
use super::{Error, NaiveDate, Result, Services, Value, registry};
use reqwest::{Client, RequestBuilder};
use scraper::{Html, Selector};
use std::{sync::OnceLock, time::Duration};

mod directory;
mod orders;
pub use orders::*;
mod venues;
pub use directory::Directory;
pub use venues::{Availability, PublicVenues, VenueProject, Venues};

/// 无需账号的校园查询。创建入口不发请求。
///
/// ```no_run
/// use xjtu_login_core::service::{Channel, PublicServices, Result};
/// # async fn demo() -> Result<()> {
/// let notices = PublicServices::new().notices().latest(Channel::Dean).await?;
/// # Ok(())
/// # }
/// ```
///
/// ```compile_fail
/// use xjtu_login_core::service::PublicServices;
/// let _ = PublicServices::new().academic();
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicServices;

impl PublicServices {
    pub const fn new() -> Self {
        Self
    }
    pub fn bus(&self) -> PublicBus {
        PublicBus
    }
    pub fn notices(&self) -> Notices {
        Notices
    }
    pub fn directory(&self) -> Directory {
        Directory
    }
    pub fn venues(&self) -> PublicVenues {
        PublicVenues
    }
}

impl Services {
    pub fn bus(&self) -> Bus<'_> {
        Bus(self)
    }
    pub fn notices(&self) -> Notices {
        PublicServices.notices()
    }
    pub fn directory(&self) -> Directory {
        PublicServices.directory()
    }
    pub fn venues(&self) -> Venues<'_> {
        Venues(self)
    }
}
fn client() -> Result<&'static Client> {
    static ANONYMOUS: OnceLock<Result<Client>> = OnceLock::new();
    ANONYMOUS
        .get_or_init(|| {
            Client::builder()
                .user_agent("xjtu-login-core")
                .cookie_store(false)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .referer(false)
                .timeout(Duration::from_secs(20))
                .connect_timeout(Duration::from_secs(8))
                .build()
                .map_err(|_| crate::Error::Network("匿名客户端初始化").into())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn get(operation: u8) -> Result<RequestBuilder> {
    let address = registry::anonymous_url(operation)?;
    Ok(client()?.get(address))
}

async fn read(req: RequestBuilder) -> Result<Vec<u8>> {
    let response = crate::http::send(req, "公开查询").await?;
    if response.status().is_redirection() || matches!(response.status().as_u16(), 401 | 403) {
        return Err(Error::Authorization("公开查询"));
    }
    Ok(crate::http::body(response, "公开查询", 8 * 1024 * 1024).await?)
}

async fn json_body(req: RequestBuilder) -> Result<Value> {
    serde_json::from_slice(&read(req).await?).map_err(|_| crate::Error::InvalidJson.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Dean,
    Graduate,
    Student,
    Network,
    DeanExam,
    DeanCourse,
    DeanCompetition,
}
impl Channel {
    fn operation(self) -> Result<u8> {
        Ok(match self {
            Self::Dean => 55,
            Self::Graduate => 56,
            Self::Student => 58,
            Self::Network => 57,
            Self::DeanExam => 112,
            Self::DeanCourse => 113,
            Self::DeanCompetition => 114,
        })
    }
}

pub struct Notices;
/// 未登录时仅开放公开班线。
///
/// ```compile_fail
/// use xjtu_login_core::service::PublicServices;
/// let _ = PublicServices::new().bus().reservations();
/// ```
pub struct PublicBus;
pub struct Bus<'a>(pub(super) &'a Services);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub channel: Channel,
    pub title: String,
    pub url: String,
    pub date: Option<String>,
    pub category: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticePage {
    pub items: Vec<Notice>,
    pub next_page: Option<u32>,
}

impl Notices {
    fn page_request(
        &self,
        channel: Channel,
        page: Option<u32>,
    ) -> Result<(String, RequestBuilder)> {
        let base = registry::anonymous_url(channel.operation()?)?;
        let target = match page {
            None => base.to_owned(),
            Some(n) if (1..=5000).contains(&n) => {
                let stem = base.strip_suffix(".htm").ok_or(Error::Input("频道分页"))?;
                format!("{stem}/{n}.htm")
            }
            Some(_) => return Err(Error::Input("公告页码")),
        };
        Ok((target.clone(), client()?.get(target)))
    }
    /// 返回公告列表中的同源文章，不自动打开详情页。
    pub async fn latest(&self, channel: Channel) -> Result<Vec<Notice>> {
        Ok(self.page(channel, None).await?.items)
    }
    /// 按博达站群页码读取历史公告页；首页传 `None`，后续页传上一页返回的 `next_page`。
    pub async fn page(&self, channel: Channel, page: Option<u32>) -> Result<NoticePage> {
        let (page_url, req) = self.page_request(channel, page)?;
        let content = read(req).await?;
        parse_notice_page(channel, &page_url, &String::from_utf8_lossy(&content))
    }
}

fn strip_notice_category(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    for (open, close) in [('[', ']'), ('【', '】')] {
        if let Some(rest) = trimmed.strip_prefix(open)
            && let Some(end) = rest.find(close)
        {
            let cat = rest[..end].trim();
            let remain = rest[end + close.len_utf8()..].trim();
            if !cat.is_empty() && !remain.is_empty() {
                return (Some(cat.to_owned()), remain.to_owned());
            }
        }
    }
    (None, trimmed.to_owned())
}

fn extract_notice_date(text: &str) -> Option<String> {
    static DATE_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = DATE_RE.get_or_init(|| {
        regex::Regex::new(r"(\d{4})[-/年.](\d{1,2})[-/月.](\d{1,2})").expect("notice date regex")
    });
    let caps = re.captures(text)?;
    let y: u32 = caps.get(1)?.as_str().parse().ok()?;
    let m: u32 = caps.get(2)?.as_str().parse().ok()?;
    let d: u32 = caps.get(3)?.as_str().parse().ok()?;
    if (2000..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
        Some(format!("{y:04}-{m:02}-{d:02}"))
    } else {
        None
    }
}

fn extract_next_page(doc: &Html, page_url: &url::Url, channel_url: &str) -> Option<u32> {
    let stem = channel_url.rsplit('/').next()?.strip_suffix(".htm")?;
    let sel = Selector::parse("a[href]").ok()?;
    for a in doc.select(&sel) {
        let cls = a.value().attr("class").unwrap_or_default();
        let label = a.text().collect::<String>();
        let is_next = cls
            .split_whitespace()
            .any(|c| c.eq_ignore_ascii_case("Next"))
            || label.contains("下页")
            || label.contains("下一页");
        if !is_next {
            continue;
        }
        let Some(href) = a.value().attr("href") else {
            continue;
        };
        let Ok(resolved) = page_url.join(href) else {
            continue;
        };
        if resolved.origin() != page_url.origin() {
            continue;
        }
        let path = resolved.path();
        let marker = format!("/{stem}/");
        if let Some(pos) = path.rfind(&marker) {
            let tail = &path[pos + marker.len()..];
            if let Some(num_str) = tail.strip_suffix(".htm")
                && let Ok(n) = num_str.parse::<u32>()
                && (1..=5000).contains(&n)
            {
                return Some(n);
            }
        }
    }
    None
}

fn parse_notice_page(channel: Channel, current_url: &str, html: &str) -> Result<NoticePage> {
    let channel_base = registry::anonymous_url(channel.operation()?)?;
    let base = url::Url::parse(current_url).map_err(|_| Error::Input("频道"))?;
    let doc = Html::parse_document(html);
    let sel = Selector::parse("a[href*='info/']").map_err(|_| Error::Schema("公告链接"))?;
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for a in doc.select(&sel) {
        let Some(mut link) = a.attr("href").and_then(|s| base.join(s).ok()) else {
            continue;
        };
        if link.origin() != base.origin()
            || !link.username().is_empty()
            || link.password().is_some()
            || !link.path().contains("/info/")
        {
            continue;
        }
        link.set_fragment(None);
        let raw_text = a
            .text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let (text_cat, stripped_text) = strip_notice_category(&raw_text);
        let attr_title = a
            .attr("title")
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty());
        let (attr_cat, clean_attr) = attr_title
            .as_deref()
            .map(strip_notice_category)
            .unwrap_or((None, String::new()));
        let category = text_cat.or(attr_cat);
        let title = if !clean_attr.is_empty() {
            clean_attr
        } else {
            stripped_text
        };
        let date = a
            .ancestors()
            .filter_map(scraper::ElementRef::wrap)
            .find(|el| matches!(el.value().name(), "li" | "tr" | "dd" | "article" | "div"))
            .and_then(|el| extract_notice_date(&el.text().collect::<String>()))
            .or_else(|| extract_notice_date(&raw_text));
        if !title.is_empty() && seen.insert(link.clone()) {
            out.push(Notice {
                channel,
                title,
                url: link.into(),
                date,
                category,
            })
        }
    }
    if out.is_empty() {
        return Err(Error::Schema("公告列表"));
    }
    let next_page = extract_next_page(&doc, &base, channel_base);
    Ok(NoticePage {
        items: out,
        next_page,
    })
}

impl Bus<'_> {
    /// 公开班线与本人预约分开，始终使用无 Cookie 客户端。
    pub async fn lines(&self, date: NaiveDate) -> Result<Vec<Value>> {
        PublicBus.lines(date).await
    }
}

impl PublicBus {
    pub async fn lines(&self, date: NaiveDate) -> Result<Vec<Value>> {
        let v = json_body(
            get(54)?
                .header("Referer", "https://xjbus.xjtu.edu.cn/h5/")
                .query(&[
                    ("date", date.to_string().as_str()),
                    ("lineId", ""),
                    ("busLabelId", ""),
                    ("keyWord", ""),
                ]),
        )
        .await?;
        parse_lines(v)
    }
}
fn parse_lines(mut value: Value) -> Result<Vec<Value>> {
    if (value["success"] == true || value["success"] == "true")
        && let Some(Value::Array(lines)) = value.get_mut("data")
    {
        return Ok(std::mem::take(lines));
    }
    Err(Error::Schema("班线"))
}

pub(super) async fn textbooks(keyword: &str, page: u32) -> Result<Value> {
    let keyword = keyword.trim();
    if keyword.is_empty()
        || keyword.chars().count() > 128
        || keyword.chars().any(char::is_control)
        || !(1..=200).contains(&page)
    {
        return Err(Error::Input("教材关键词或页码"));
    }
    let value = json_body(
        get(101)?
            .header("Referer", "https://jiaocai.lib.xjtu.edu.cn/")
            .query(&[
                ("wfwfid", "17071"),
                ("keyWord", keyword),
                ("pageIndex", &page.to_string()),
                ("pageSize", "20"),
                ("pageId", "13858"),
                ("searchStrategy", "0"),
                ("searchId", "10700"),
            ]),
    )
    .await?;
    if !value["data"]["dataList"].is_array() {
        return Err(Error::Schema("教材检索"));
    }
    Ok(value)
}

pub(super) async fn running_rules() -> Result<String> {
    let content = read(
        get(95)?
            .header("X-Requested-With", "XMLHttpRequest")
            .header(
                "Referer",
                "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/view/h5xajt/",
            ),
    )
    .await?;
    parse_rules(&String::from_utf8_lossy(&content))
}

fn parse_rules(html: &str) -> Result<String> {
    let doc = Html::parse_document(html);
    let selector = Selector::parse("body").map_err(|_| Error::Schema("乐跑规则"))?;
    let body = doc
        .select(&selector)
        .next()
        .ok_or(Error::Schema("乐跑规则"))?;
    let text = body
        .descendants()
        .filter_map(|node| {
            let value = node.value().as_text()?;
            if node
                .ancestors()
                .filter_map(|a| a.value().as_element())
                .any(|e| matches!(e.name(), "style" | "script" | "noscript" | "template"))
            {
                return None;
            }
            Some(value.trim())
        })
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let terms = [
        "跑步",
        "运动",
        "公里",
        "晨跑",
        "配速",
        "里程",
        "有效次数",
        "乐跑",
        "计分",
        "规则",
        "打卡",
        "跑分",
        "跑量",
        "有效距离",
        "计次",
        "合格",
    ];
    if text.contains("{{") && text.contains("}}") {
        return Ok([
            "学校平台暂未返回可读的规则正文；以下为公开规则摘要，具体以体育中心本学期通知及乐跑平台为准。",
            "本科生体育课平时锻炼出勤分 A、B 两类，各 10 分；公开细则为两类各需 20 次满分（A20+B20），A 类超出可抵 B 类，B 类不可抵 A 类。",
            "步道乐跑单次有效一般要求：男生≥2 km、配速 2′30″–7′30″/km；女生≥2 km、配速 3′30″–10′/km。",
            "每天最多 1 次、每周最多 4 次计入体育成绩，超出部分仅记录；研究生体育研修为积分制，不适用上述次数规则。",
        ]
        .join("\n"));
    }
    if text.chars().filter(|c| !c.is_whitespace()).count() < 30
        || terms.iter().filter(|t| text.contains(**t)).count() < 3
    {
        return Err(Error::Schema("乐跑规则"));
    }
    Ok(text)
}
#[cfg(test)]
mod tests;
