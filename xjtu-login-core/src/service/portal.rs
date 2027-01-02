//! 办事待办、消息、校园服务与日程共享门户授权。只向核验过的操作发送令牌。
use super::registry::{self, Auth};
use super::token::SiteToken;
use super::{Bus, Error, Part, PortalUser, Profile, Result, Services, required};
use crate::{SsoSite, Value};
use std::{collections::BTreeMap, future::IntoFuture, pin::Pin};

/// 办事待办与跨领域的待办查询。
///
/// ```no_run
/// use xjtu_login_core::service::prelude::*;
/// # async fn example(svc: &Services) -> Result<()> {
/// let tasks = svc.tasks();
/// let page = tasks.todos(1).await?;
/// let counts = tasks.counts().await?;
/// let total = counts.todos.require()?;
/// let optional_other = counts.other.value();
/// # Ok(())
/// # }
/// ```
pub struct Tasks<'a>(pub(super) &'a Services);
/// 本人日程与日期范围内的综合安排。
pub struct Agenda<'a>(pub(super) &'a Services);
/// 消息列表和本人消息记录。列表查询不会自动打开详情。
///
/// ```no_run
/// use xjtu_login_core::service::prelude::*;
/// # async fn example(svc: &Services) -> Result<()> {
/// let messages = svc.messages();
/// let unread = messages.unread_count().await?;
/// let first_page = messages.list(1).await?;
/// let history = messages.history(1).await?;
/// let count = history.total_count;
/// // 只对用户选择的消息准备详情。确认打开会影响已读状态。
/// let draft = messages.detail("selected-record-id")?;
/// let id = draft.preview();
/// # Ok(())
/// # }
/// ```
pub struct Messages<'a>(&'a Services);
/// 校园办事服务。本人预约与校车预约采用不同的筛选条件。
///
/// ```no_run
/// use xjtu_login_core::service::prelude::*;
/// # async fn example(svc: &Services) -> Result<()> {
/// let bookings = svc.campus().reservations().await?;
/// let bus = svc.bus().reservations().page(2).await?;
/// let total = bus.total;
/// # Ok(())
/// # }
/// ```
pub struct Campus<'a>(&'a Services);

/// 三个计数各自独立，可能部分失败。不要将它们相加作为总数。
pub struct TaskCounts {
    pub todos: Part<u64>,
    pub by_app: Part<BTreeMap<String, u64>>,
    pub other: Part<u64>,
}

/// 服务端实际返回的消息记录页。分页元数据来自响应，不由记录条数推算。
#[derive(serde::Serialize)]
pub struct MessageHistory {
    pub records: Vec<Value>,
    pub page_index: u32,
    pub page_size: u32,
    pub total_count: u64,
    pub total_pages: u64,
}

impl Services {
    pub fn tasks(&self) -> Tasks<'_> {
        Tasks(self)
    }

    pub fn messages(&self) -> Messages<'_> {
        Messages(self)
    }

    pub fn campus(&self) -> Campus<'_> {
        Campus(self)
    }

    pub fn agenda(&self) -> Agenda<'_> {
        Agenda(self)
    }

    async fn portal_identity(&self) -> Result<PortalUser> {
        let data = self.portal_data(Read::Identity).await?;
        let attributes = &data["attributes"];
        Ok(PortalUser {
            name: required(attributes, "userName")?,
            user_no: required(attributes, "userUid")?,
        })
    }

    async fn portal_todos(&self, page: u32) -> Result<Vec<Value>> {
        let mut data = self.portal_data(Read::Todos(page)).await?;
        array(
            data.get_mut("items")
                .ok_or(Error::Schema("办事待办"))?
                .take(),
            "办事待办",
        )
    }

    async fn portal_messages(&self, page: u32) -> Result<Vec<Value>> {
        array(self.portal_data(Read::Messages(page)).await?, "消息列表")
    }

    async fn portal_data(&self, read: Read<'_>) -> Result<Value> {
        let token = self.site_token(SsoSite::Portal).await?;
        read.fetch(&token).await
    }
}

impl Profile<'_> {
    /// 门户姓名与本人编号。此编号不能替代学堂课程使用的数字 ID。
    pub async fn identity(&self) -> Result<PortalUser> {
        self.0.portal_identity().await
    }
}

impl Tasks<'_> {
    /// 办事待办，每页 30 条。
    pub async fn todos(&self, page: u32) -> Result<Vec<Value>> {
        self.0.portal_todos(page).await
    }

    /// 复用同一会话的授权，并发查询各项计数。
    pub async fn counts(&self) -> Result<TaskCounts> {
        let token = self.0.site_token(SsoSite::Portal).await?;
        let (todos, apps, other) = tokio::join!(
            Read::TodoCount.fetch(&token),
            Read::AppCounts.fetch(&token),
            Read::OtherCount.fetch(&token),
        );
        TaskCounts::parse(todos, apps, other)
    }

    /// 只读逾期提醒配置，保留服务端的原始布尔与数值语义。
    pub async fn overdue_settings(&self) -> Result<Value> {
        let data = self.0.portal_data(Read::OverdueSettings).await?;
        if !data.is_object() {
            return Err(Error::Schema("逾期提醒设置"));
        }
        Ok(data)
    }
}

impl Agenda<'_> {
    /// 本人登记的日程，采用服务端默认时间窗口。
    pub async fn events(&self) -> Result<Vec<Value>> {
        array(self.0.portal_data(Read::Events).await?, "个人日程")
    }
}

impl Messages<'_> {
    /// 取指定页的消息列表，每页 30 条。页码原样传给服务端。
    pub async fn list(&self, page: u32) -> Result<Vec<Value>> {
        self.0.portal_messages(page).await
    }

    /// 取指定页的消息记录，每页 10 条。
    pub async fn history(&self, page: u32) -> Result<MessageHistory> {
        MessageHistory::parse(self.0.portal_data(Read::History(page)).await?)
    }
}

impl<'a> Campus<'a> {
    /// 获取办事服务分类。分类可见不意味着有权访问其中的每个服务。
    pub async fn categories(&self) -> Result<Vec<Value>> {
        array(self.0.portal_data(Read::Categories).await?, "服务分类")
    }
}

/// 消息详情打开时可能被标记为已读。准备阶段只检查 ID，确认消耗当前对象。
#[must_use = "仅在用户明确打开消息时 confirm，禁止预取"]
pub struct MessageDetail<'a> {
    created: std::time::Instant,
    svc: &'a Services,
    id: String,
    mode: crate::AccessMode,
    generation: std::sync::Weak<crate::session::RouteSession>,
}

impl<'a> Messages<'a> {
    /// 查询未读数量。只使用新版消息计数接口，单独读取 count，不汇总其他计数器。
    pub async fn unread_count(&self) -> Result<u64> {
        unsigned(
            &self.0.portal_data(Read::Unread).await?["count"],
            "未读消息数",
        )
    }

    /// 先从本人消息记录中取得 id，此处不会自动打开详情。
    pub fn detail(&self, id: impl Into<String>) -> Result<MessageDetail<'a>> {
        let id = id.into();
        if id.is_empty()
            || id.len() > 200
            || id.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Input("消息记录 ID"));
        }
        let mode = self
            .0
            .policy
            .expected(&self.0.ctx, &SsoSite::Portal.entry_url());
        Ok(MessageDetail {
            created: std::time::Instant::now(),
            svc: self.0,
            id,
            mode,
            generation: std::sync::Arc::downgrade(&self.0.ctx.route(mode)),
        })
    }
}

impl MessageDetail<'_> {
    fn check_generation(&self) -> Result<()> {
        if self.created.elapsed() >= std::time::Duration::from_secs(60) {
            return Err(Error::DraftExpired("消息详情"));
        }
        if self
            .generation
            .ptr_eq(&std::sync::Arc::downgrade(&self.svc.ctx.route(self.mode)))
        {
            Ok(())
        } else {
            Err(crate::Error::SessionExpired.into())
        }
    }

    pub fn preview(&self) -> &str {
        &self.id
    }

    /// 仅发起一次 GET。服务端可能同时更新已读状态，结果不明时先检查消息记录。
    pub async fn confirm(self) -> Result<Value> {
        self.check_generation()?;
        let token = self.svc.site_token(SsoSite::Portal).await?;
        self.check_generation()?;
        let body = token
            .write_once(12, |client, value| {
                portal_get(client, registry::url(12), value).query(&[("id", self.id.as_str())])
            })
            .await?;
        let detail = data(body).map_err(|e| match e {
            Error::Schema(_) => Error::OutcomeUnknown("消息已读状态"),
            other => other,
        })?;
        if !detail.is_object() {
            return Err(Error::OutcomeUnknown("消息已读状态"));
        }
        Ok(detail)
    }
}

/// 原移动端「我的服务」目录。接口可能返回 HTTP 404，不用推荐服务替代。
#[must_use]
pub struct MyServices<'a> {
    svc: &'a Services,
    keyword: String,
}

/// 校内官方服务门户入口（如宿舍用电缴费、网费缴纳）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ServicePortal {
    pub name: String,
    pub category: Option<String>,
    pub direct_url: String,
    pub webvpn_url: String,
    pub intranet: bool,
    pub host: String,
}

fn is_allowed_campus_host(host: &str) -> bool {
    let clean = host.trim().to_ascii_lowercase();
    if clean == "xjtu.edu.cn" || clean.ends_with(".xjtu.edu.cn") {
        return true;
    }
    if clean.starts_with("202.117.") || clean.starts_with("10.") {
        return true;
    }
    if let Some(rest) = clean.strip_prefix("172.")
        && let Some((second, _)) = rest.split_once('.')
        && let Ok(n) = second.parse::<u8>()
    {
        return (16..=31).contains(&n);
    }
    false
}

fn truthy_flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64() == Some(1),
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "y"),
        _ => false,
    }
}

fn portal_priority(name: &str) -> u8 {
    if name.contains("兴庆") && name.contains("用电") {
        0
    } else if name.contains("创新港") && name.contains("用电") {
        1
    } else if name.contains("用电") || name.contains("电费") {
        2
    } else if name.contains("水电") {
        3
    } else {
        4
    }
}

fn extract_portal_url(map: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(u) = [
        "mobileUrl",
        "h5Url",
        "appUrl",
        "serviceUrl",
        "service_url",
        "url",
        "pcUrl",
        "linkUrl",
        "jumpUrl",
        "targetUrl",
    ]
    .iter()
    .find_map(|k| {
        map.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    }) {
        return Some(u.to_owned());
    }
    if let Some(mobile) = map.get("mobileTerminal").and_then(Value::as_object)
        && let Some(u) = mobile
            .get("serviceUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    {
        return Some(u.to_owned());
    }
    if let Some(terminals) = map.get("serviceTerminals").and_then(Value::as_array) {
        let mut fallback = None;
        for term in terminals {
            let Some(tm) = term.as_object() else { continue };
            let Some(u) = tm
                .get("serviceUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            else {
                continue;
            };
            let is_mobile = matches!(
                tm.get("terminalType"),
                Some(Value::String(s)) if s == "2"
            ) || tm.get("terminalType").and_then(Value::as_i64) == Some(2);
            if is_mobile {
                return Some(u.to_owned());
            }
            if fallback.is_none() {
                fallback = Some(u.to_owned());
            }
        }
        if fallback.is_some() {
            return fallback;
        }
    }
    None
}

fn push_service_portal(
    name: &str,
    url_raw: &str,
    cat: Option<&str>,
    map: &serde_json::Map<String, Value>,
    out: &mut Vec<ServicePortal>,
) {
    let Ok(parsed) = url::Url::parse(url_raw) else { return };
    let Some(host) = parsed.host_str().map(str::to_owned) else { return };
    if !is_allowed_campus_host(&host) {
        return;
    }
    let is_ip = host.parse::<std::net::IpAddr>().is_ok();
    let intranet = [
        "useVpn",
        "needLocalNetWork",
        "isIntranet",
        "inCampus",
        "isInner",
        "needVpn",
        "schoolInner",
        "isLan",
    ]
    .iter()
    .any(|k| map.get(*k).is_some_and(truthy_flag))
        || name.contains("宿舍用电")
        || is_ip
        || parsed.scheme() == "http";
    let webvpn_url = crate::webvpn::address(crate::AccessMode::WebVpn, &parsed)
        .map(|w| w.to_string())
        .unwrap_or_else(|_| parsed.to_string());
    let direct_url = parsed.to_string();
    if !out.iter().any(|p| p.name == name && p.direct_url == direct_url) {
        out.push(ServicePortal {
            name: name.to_owned(),
            category: cat.map(str::to_owned),
            direct_url,
            webvpn_url,
            intranet,
            host,
        });
    }
}

/// 发现结果与无敏感信息的简要诊断信息。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ElectricityDiscovery {
    pub portals: Vec<ServicePortal>,
    pub debug: String,
}

fn collect_electricity_portals(
    val: &Value,
    parent_category: Option<&str>,
    out: &mut Vec<ServicePortal>,
    pending_ids: &mut Vec<(String, String, Option<String>)>,
    notes: &mut Vec<String>,
) {
    match val {
        Value::Array(items) => {
            for item in items {
                collect_electricity_portals(item, parent_category, out, pending_ids, notes);
            }
        }
        Value::Object(map) => {
            let own_cat = ["categoryName", "typeName", "groupName"]
                .iter()
                .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()));
            let cat = own_cat.or(parent_category);

            let name = ["serviceName", "service_name", "name", "title", "appName"]
                .iter()
                .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()));
            let matched = name.is_some_and(|n| {
                ["用电", "电费", "缴网费", "网络信息服务缴费", "水电", "缴费", "宿舍"]
                    .iter()
                    .any(|kw| n.contains(kw))
            });

            if let Some(n) = name && matched {
                if let Some(u) = extract_portal_url(map) {
                    let before = out.len();
                    push_service_portal(n, &u, cat, map, out);
                    if out.len() == before && notes.len() < 8 {
                        let host = url::Url::parse(&u).ok().and_then(|p| p.host_str().map(str::to_owned)).unwrap_or_default();
                        notes.push(format!("skip:{n}@{host}"));
                    }
                } else if let Some(id) = map.get("id").or_else(|| map.get("serviceId")).and_then(|v| match v {
                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Value::Number(num) => Some(num.to_string()),
                    _ => None,
                }) && !pending_ids.iter().any(|(pid, _, _)| pid == &id)
                {
                    pending_ids.push((id, n.to_owned(), cat.map(str::to_owned)));
                } else if notes.len() < 4 {
                    let keys: Vec<&str> = map.keys().take(6).map(String::as_str).collect();
                    notes.push(format!("nourl:{n}[{}]", keys.join(",")));
                }
            }

            for child_key in [
                "aggregationServices",
                "aggregationServiceList",
                "children",
                "childServices",
                "childrenList",
                "services",
                "serviceList",
                "items",
                "list",
                "appList",
                "subServices",
                "appInfoList",
            ] {
                if let Some(child) = map.get(child_key) {
                    collect_electricity_portals(child, cat, out, pending_ids, notes);
                }
            }
        }
        _ => {}
    }
}

impl<'a> Campus<'a> {
    pub fn my_services(&self) -> MyServices<'a> {
        MyServices {
            svc: self.0,
            keyword: String::new(),
        }
    }

    /// 发现一网通办 / 移动交大中官方配置的宿舍用电缴费与网费入口（含 WebVPN 改写地址）。
    pub async fn electricity_portals(&self) -> Result<Vec<ServicePortal>> {
        Ok(self.electricity_portals_with_debug().await?.portals)
    }

    pub async fn electricity_portals_with_debug(&self) -> Result<ElectricityDiscovery> {
        let token = self.0.site_token(SsoSite::Portal).await?;
        let list_url = registry::read_url(119, Auth::Portal)?;
        let info_url = registry::read_url(120, Auth::Portal)?;

        let mut found = Vec::new();
        let mut pending_ids = Vec::new();
        let mut notes = Vec::new();
        let mut diag = Vec::new();
        let searches = [
            ("用电", "false"),
            ("电费", "false"),
            ("网费", "false"),
            ("缴费", "false"),
            ("", "false"),
        ];
        for (kw, show_public) in searches {
            let resp = token
                .read(|client, value| {
                    portal_post(client, list_url, value)
                        .query(&[
                            ("kw", kw),
                            ("showPublic", show_public),
                            ("serviceType", "1,2,3,4,5"),
                        ])
                        .json(&serde_json::json!({}))
                })
                .await;
            match resp {
                Ok(raw) => {
                    let code = raw.get("code").map(|c| c.to_string()).unwrap_or_else(|| "?".into());
                    match data(raw) {
                        Ok(payload) => {
                            let before = found.len() + pending_ids.len();
                            collect_electricity_portals(&payload, None, &mut found, &mut pending_ids, &mut notes);
                            let shape = match &payload {
                                Value::Array(a) => format!("arr({})", a.len()),
                                Value::Object(m) => format!("obj({})", m.keys().take(4).cloned().collect::<Vec<_>>().join(",")),
                                _ => "other".into(),
                            };
                            diag.push(format!("kw={kw}:{shape}:+{}", (found.len() + pending_ids.len()).saturating_sub(before)));
                            if !found.is_empty() && kw.is_empty() {
                                break;
                            }
                        }
                        Err(e) => diag.push(format!("kw={kw}:code={code}:{e:?}")),
                    }
                }
                Err(e) => diag.push(format!("kw={kw}:err={e:?}")),
            }
            if found.iter().any(|p| p.name.contains("兴庆")) && found.iter().any(|p| p.name.contains("创新港")) {
                break;
            }
        }

        // Also try querying OP-119 with APP / H5 terminal headers in case dorm electricity is mobile-only!
        for (device, kw) in [("APP", "用电"), ("APP", "缴费"), ("H5", "用电"), ("APP", "")] {
            let resp = token
                .read(|client, value| {
                    client
                        .post(list_url)
                        .header("X-Device-Info", device)
                        .header("X-Terminal-Info", device)
                        .header("X-Id-Token", value)
                        .query(&[
                            ("kw", kw),
                            ("showPublic", "false"),
                            ("serviceType", "1,2,3,4,5"),
                        ])
                        .json(&serde_json::json!({}))
                })
                .await;
            if let Ok(raw) = resp && let Ok(payload) = data(raw) {
                let before = found.len();
                collect_electricity_portals(&payload, None, &mut found, &mut pending_ids, &mut notes);
                if found.len() > before || kw == "用电" {
                    let cnt = match &payload {
                        Value::Array(a) => a.len(),
                        _ => 0,
                    };
                    diag.push(format!("{device}:{kw}:arr({cnt}):+{}", found.len().saturating_sub(before)));
                }
            }
            if found.iter().any(|p| p.name.contains("兴庆")) && found.iter().any(|p| p.name.contains("创新港")) {
                break;
            }
        }

        // Follow up any matched electricity item that lacks an inline URL via getServiceInfo.
        for (id, fallback_name, cat) in pending_ids.into_iter().take(16) {
            let resp = token
                .read(|client, value| {
                    portal_get(client, info_url, value).query(&[("id", id.as_str())])
                })
                .await;
            match resp {
                Ok(raw) => match data(raw) {
                    Ok(detail) => {
                        if let Some(map) = detail.as_object() {
                            collect_electricity_portals(&detail, cat.as_deref(), &mut found, &mut Vec::new(), &mut notes);
                            if let Some(u) = extract_portal_url(map) {
                                let name = ["serviceName", "service_name", "name"]
                                    .iter()
                                    .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                                    .unwrap_or(&fallback_name);
                                push_service_portal(name, &u, cat.as_deref(), map, &mut found);
                            } else if notes.len() < 8 {
                                let keys: Vec<&str> = map.keys().take(10).map(String::as_str).collect();
                                notes.push(format!("info-nourl:{fallback_name}[{}]", keys.join(",")));
                            }
                        }
                    }
                    Err(e) => notes.push(format!("info-data-err:{fallback_name}:{e:?}")),
                },
                Err(e) => notes.push(format!("info-err:{fallback_name}:{e:?}")),
            }
        }

        if !notes.is_empty() {
            diag.extend(notes);
        }

        found.sort_by_key(|p| portal_priority(&p.name));
        Ok(ElectricityDiscovery {
            portals: found,
            debug: diag.join(" | "),
        })
    }

    /// 本人待使用的场馆和会议室预约，默认第 1 页。
    pub fn reservations(&self) -> Reservations<'a> {
        Reservations {
            svc: self.0,
            source: ReservationSource::Campus,
            page: 1,
        }
    }
}

impl MyServices<'_> {
    pub fn keyword(mut self, keyword: impl Into<String>) -> Self {
        self.keyword = keyword.into();
        self
    }
}

impl<'a> IntoFuture for MyServices<'a> {
    type Output = Result<Vec<Value>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.keyword.chars().count() > 128 || self.keyword.chars().any(char::is_control) {
                return Err(Error::Input("服务关键词"));
            }
            let kw = self.keyword.trim();
            match self.svc.portal_data(Read::MyServices(kw)).await {
                Ok(services) => array(services, "我的服务"),
                Err(Error::Request(crate::Error::Http(_, status)))
                    if status.as_u16() == 404 || status.is_server_error() =>
                {
                    let cats = self.svc.campus().categories().await?;
                    let kw_lower = kw.to_lowercase();
                    let mut flattened = Vec::new();
                    for cat in cats {
                        let nested = ["services", "serviceList", "children", "items", "list"]
                            .into_iter()
                            .find_map(|k| cat.get(k).and_then(Value::as_array));
                        if let Some(items) = nested {
                            for item in items {
                                let matches_kw = kw_lower.is_empty()
                                    || ["serviceName", "name", "title", "categoryName", "summary"]
                                        .into_iter()
                                        .filter_map(|k| item.get(k).and_then(Value::as_str))
                                        .any(|s| s.to_lowercase().contains(&kw_lower));
                                if matches_kw {
                                    flattened.push(item.clone());
                                }
                            }
                        } else {
                            let matches_kw = kw_lower.is_empty()
                                || ["categoryName", "name", "title", "serviceName"]
                                    .into_iter()
                                    .filter_map(|k| cat.get(k).and_then(Value::as_str))
                                    .any(|s| s.to_lowercase().contains(&kw_lower));
                            if matches_kw {
                                flattened.push(cat);
                            }
                        }
                    }
                    Ok(flattened)
                }
                Err(e) => Err(e),
            }
        })
    }
}

impl<'a> Bus<'a> {
    /// 本人待使用的校车预约，默认第 1 页。与匿名班线使用不同的授权。
    pub fn reservations(&self) -> Reservations<'a> {
        Reservations {
            svc: self.0,
            source: ReservationSource::Bus,
            page: 1,
        }
    }
}

#[derive(Clone, Copy)]
enum ReservationSource {
    Campus,
    Bus,
}

/// 每页 20 条，页码从 1 开始。只读取当前账户的待使用预约。
#[must_use]
pub struct Reservations<'a> {
    svc: &'a Services,
    source: ReservationSource,
    page: u32,
}

impl Reservations<'_> {
    pub fn page(mut self, page: u32) -> Self {
        self.page = page;
        self
    }
}

impl<'a> IntoFuture for Reservations<'a> {
    type Output = Result<ReservationPage>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.page == 0 {
                return Err(Error::Input("预约页码从 1 开始"));
            }
            let result = self
                .svc
                .portal_data(Read::Reservations(self.source, self.page))
                .await?;
            ReservationPage::parse(result, self.page)
        })
    }
}

/// 若服务仅给出预约总数，records 保持 None，不能据此显示空列表。
#[derive(serde::Serialize)]
pub struct ReservationPage {
    pub current: u32,
    pub total: u64,
    pub records: Option<Vec<Value>>,
}

fn unsigned(value: &Value, field: &'static str) -> Result<u64> {
    value
        .as_u64()
        .or_else(|| {
            let s = value.as_str()?;
            s.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| s.parse().ok())?
        })
        .ok_or(Error::Schema(field))
}

impl ReservationPage {
    fn parse(mut value: Value, page: u32) -> Result<Self> {
        let total = unsigned(&value["total"], "预约总数")?;
        let current = match value.get("current") {
            None => page,
            Some(n) => u32::try_from(unsigned(n, "预约页码")?)
                .ok()
                .filter(|n| *n > 0)
                .ok_or(Error::Schema("预约页码"))?,
        };
        let records = match value.get_mut("records") {
            Some(v) => Some(array(v.take(), "预约记录")?),
            None => None,
        };
        Ok(Self {
            current,
            total,
            records,
        })
    }
}

fn portal_get(client: &crate::Requester, url: &'static str, value: &str) -> crate::RequestBuilder {
    client
        .get(url)
        .header("X-Device-Info", "PC")
        .header("X-Terminal-Info", "PC")
        .header("X-Id-Token", value)
}

fn portal_post(client: &crate::Requester, url: &'static str, value: &str) -> crate::RequestBuilder {
    client
        .post(url)
        .header("X-Device-Info", "PC")
        .header("X-Terminal-Info", "PC")
        .header("X-Id-Token", value)
}

// 仅允许固定门户操作。打开消息虽为 GET，也不能进入此处的只读重试流程。
#[derive(Clone, Copy)]
enum Read<'a> {
    Identity,
    Todos(u32),
    Messages(u32),
    TodoCount,
    AppCounts,
    OtherCount,
    OverdueSettings,
    Events,
    History(u32),
    Unread,
    MyServices(&'a str),
    Categories,
    Reservations(ReservationSource, u32),
}

impl Read<'_> {
    fn request(self) -> (u8, Vec<(&'static str, String)>) {
        let paged = |id, page: u32, size: u32| {
            (
                id,
                vec![
                    ("pageIndex", page.to_string()),
                    ("pageSize", size.to_string()),
                ],
            )
        };
        match self {
            Self::Identity => (1, vec![]),
            Self::Todos(page) => paged(2, page, 30),
            Self::Messages(page) => paged(3, page, 30),
            Self::TodoCount => (5, vec![]),
            Self::AppCounts => (6, vec![]),
            Self::OtherCount => (7, vec![]),
            Self::OverdueSettings => (8, vec![]),
            Self::Events => (9, vec![]),
            Self::History(page) => paged(10, page, 10),
            Self::Unread => (11, vec![("readed", "false".into())]),
            Self::MyServices(keyword) => (
                13,
                vec![("keyWords", keyword.into()), ("platformType", "PC".into())],
            ),
            Self::Categories => (14, vec![]),
            Self::Reservations(source, page) => {
                let (id, mut query) = match source {
                    ReservationSource::Campus => {
                        (15, vec![("state", "1".into()), ("useState", "0".into())])
                    }
                    ReservationSource::Bus => (16, vec![("status", "1".into())]),
                };
                query.extend([("current", page.to_string()), ("size", "20".into())]);
                (id, query)
            }
        }
    }

    async fn fetch(self, token: &SiteToken) -> Result<Value> {
        let (id, query) = self.request();
        let url = registry::read_url(id, Auth::Portal)?;
        let op = registry::operation(id);
        if op.method != reqwest::Method::GET || !op.allows_refresh() {
            return Err(Error::Unsupported("门户读取策略"));
        }
        let response = token
            .read(|client, value| {
                let request = portal_get(client, url, value);
                if query.is_empty() {
                    request
                } else {
                    request.query(&query)
                }
            })
            .await?;
        if matches!(self, Self::Reservations(..)) {
            reservation_data(response)
        } else {
            data(response)
        }
    }
}

fn reservation_data(mut value: Value) -> Result<Value> {
    // 部分预约响应除 code 外还带 success，显式失败时不得展示缓存中的统计。
    if matches!(&value["success"], Value::Bool(false)) || value["success"] == "false" {
        return Err(Error::Schema("预约查询未成功"));
    }
    // 预约中心与校车预约返回业务码 200，不能将这一约定扩展至其他门户操作。
    if value["code"] == 200
        || value["code"] == "200"
        || value.get("code").is_none() && (value["success"] == true || value["success"] == "true")
    {
        return value
            .get_mut("data")
            .filter(|v| v.is_object())
            .map(Value::take)
            .ok_or(Error::Schema("预约分页"));
    }
    data(value)
}

fn data(mut response: Value) -> Result<Value> {
    let code = &response["code"];
    let code = code
        .as_i64()
        .or_else(|| code.as_str()?.parse().ok())
        .ok_or(Error::Schema("门户业务码"))?;
    match code {
        0 => response
            .get_mut("data")
            .filter(|v| !v.is_null())
            .map(Value::take)
            .ok_or(Error::Schema("门户数据")),
        401 | 403 => Err(Error::Authorization("门户")),
        _ => Err(Error::Business {
            operation: "门户",
            code,
        }),
    }
}

fn array(value: Value, field: &'static str) -> Result<Vec<Value>> {
    match value {
        Value::Array(rows) => Ok(rows),
        _ => Err(Error::Schema(field)),
    }
}

impl TaskCounts {
    fn parse(todos: Result<Value>, apps: Result<Value>, other: Result<Value>) -> Result<Self> {
        if [&todos, &apps, &other]
            .into_iter()
            .any(|part| part.as_ref().is_err_and(Error::identity_conflict))
        {
            return Err(Error::Identity);
        }
        Ok(Self {
            todos: todos
                .and_then(|v| v["count"].as_u64().ok_or(Error::Schema("办事待办数")))
                .into(),
            by_app: apps
                .and_then(|v| serde_json::from_value(v).map_err(|_| Error::Schema("应用待办数")))
                .into(),
            other: other
                .and_then(|v| v.as_u64().ok_or(Error::Schema("其他待办数")))
                .into(),
        })
    }
}

impl MessageHistory {
    fn parse(mut data: Value) -> Result<Self> {
        let page = data
            .get_mut("pageData")
            .and_then(Value::as_object_mut)
            .ok_or(Error::Schema("消息记录分页"))?;
        let number = |field| {
            page.get(field)
                .and_then(Value::as_u64)
                .ok_or(Error::Schema(field))
        };
        let page_index =
            u32::try_from(number("pageIndex")?).map_err(|_| Error::Schema("pageIndex"))?;
        let page_size = u32::try_from(number("pageSize")?)
            .ok()
            .filter(|size| *size > 0)
            .ok_or(Error::Schema("pageSize"))?;
        let total_count = number("totalCount")?;
        let total_pages = number("totalPages")?;
        // 目前核验到 pageData 内唯一的记录数组。多个数组时不要猜测哪一个是记录。
        let mut arrays = page.values_mut().filter(|v| v.is_array());
        let records = arrays.next().ok_or(Error::Schema("消息记录"))?.take();
        if arrays.next().is_some() {
            return Err(Error::Schema("消息记录"));
        }
        Ok(Self {
            records: array(records, "消息记录")?,
            page_index,
            page_size,
            total_count,
            total_pages,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn portal_reads_use_registered_targets_and_separate_pagination() {
        for read in [
            Read::Identity,
            Read::Todos(1),
            Read::Messages(0),
            Read::TodoCount,
            Read::AppCounts,
            Read::OtherCount,
            Read::OverdueSettings,
            Read::Events,
            Read::History(2),
            Read::Categories,
            Read::Unread,
            Read::MyServices(""),
            Read::Reservations(ReservationSource::Campus, 1),
            Read::Reservations(ReservationSource::Bus, 2),
        ] {
            let (id, _) = read.request();
            assert!(
                registry::read_url(id, Auth::Portal)
                    .unwrap()
                    .starts_with("https://")
            );
        }
        let params = |read: Read<'_>| serde_urlencoded::to_string(read.request().1).unwrap();
        assert_eq!(params(Read::History(2)), "pageIndex=2&pageSize=10");
        assert_eq!(params(Read::Messages(0)), "pageIndex=0&pageSize=30");
        assert_eq!(params(Read::Todos(1)), "pageIndex=1&pageSize=30");
        assert_eq!(params(Read::Unread), "readed=false");
        assert_eq!(
            params(Read::MyServices("a&b")),
            "keyWords=a%26b&platformType=PC"
        );
        assert_eq!(
            params(Read::Reservations(ReservationSource::Campus, 1)),
            "state=1&useState=0&current=1&size=20"
        );
        assert_eq!(
            params(Read::Reservations(ReservationSource::Bus, 3)),
            "status=1&current=3&size=20"
        );
        assert!(registry::read_url(12, Auth::Portal).is_err());
        assert!(!registry::operation(12).allows_refresh());
    }

    #[test]
    fn reservations_accept_only_verified_totals() {
        let parse = |value| ReservationPage::parse(reservation_data(value)?, 2);
        let summary = parse(json!({"code":0, "data":{"total": 3}})).unwrap();
        assert_eq!((summary.current, summary.total), (2, 3));
        assert!(summary.records.is_none());
        let actual =
            parse(json!({"code":200,"success":true,"data":{"current":1,"records":[],"total":0}}))
                .unwrap();
        assert_eq!(actual.total, 0);
        assert!(actual.records.unwrap().is_empty());
        assert!(matches!(
            data(json!({"code":200,"data":[]})),
            Err(Error::Business { code: 200, .. })
        ));
        let empty =
            parse(json!({"success":true,"data":{"total":"0","current":1,"records":[]}})).unwrap();
        assert_eq!((empty.current, empty.total), (1, 0));
        assert!(empty.records.unwrap().is_empty());
        for invalid in [
            json!({"code":0,"data":{"records":[]}}),
            json!({"code":0,"success":false,"data":{"total":5}}),
            json!({"code":0,"data":{"total":-1}}),
            json!({"success":true,"data":{"total":5,"records":"oops"}}),
            json!({"code":0,"data":{"total":5,"current":0}}),
            json!({"data":{"total":5}}),
        ] {
            assert!(parse(invalid).is_err());
        }
        assert!(matches!(
            parse(json!({"code":403,"data":{"total":0}})),
            Err(Error::Authorization(_))
        ));
    }

    #[test]
    fn unread_is_not_total_or_error() {
        let raw = json!({"count":4, "allCount":17, "thirdMsgCount":2});
        assert_eq!(unsigned(&raw["count"], "未读消息数").unwrap(), 4);
        for invalid in [
            json!(-1),
            json!(1.5),
            json!("-3"),
            json!(""),
            json!(null),
            json!(false),
        ] {
            assert!(matches!(
                unsigned(&invalid, "未读消息数"),
                Err(Error::Schema(_))
            ));
        }
    }

    #[tokio::test]
    async fn invalid_filters_and_message_preview_do_not_request() {
        use crate::{
            Account, AccountContext,
            routing::tests::{Fixture, MOCK},
        };
        let ctx = AccountContext::builder(Account::new("sample", "synthetic".into()).unwrap())
            .visitor_id("example")
            .build()
            .unwrap();
        let svc = ctx.services();
        let fixture = Fixture::new(false).await;
        MOCK.scope(fixture.clone(), async {
            assert!(matches!(
                svc.campus().reservations().page(0).await,
                Err(Error::Input(_))
            ));
            assert!(matches!(
                svc.bus().reservations().page(0).await,
                Err(Error::Input(_))
            ));
            assert!(matches!(
                svc.campus().my_services().keyword("a\\nb\n").await,
                Err(Error::Input(_))
            ));
            assert!(svc.messages().detail("").is_err());
            assert!(svc.messages().detail("x y").is_err());
            let detail = svc.messages().detail("example-01").unwrap();
            assert_eq!(detail.preview(), "example-01");
            ctx.clear_session(crate::AccessMode::Direct).unwrap();
            assert!(matches!(
                detail.confirm().await,
                Err(Error::Request(crate::Error::SessionExpired))
            ));
        })
        .await;
        assert_eq!(fixture.counts(), [0, 0, 0]);
    }

    #[test]
    fn business_failure_and_missing_data_are_not_empty_pages() {
        assert_eq!(data(json!({"code":"0","data":[]})).unwrap(), json!([]));
        assert!(matches!(
            data(json!({"code":500,"data":[]})),
            Err(Error::Business { code: 500, .. })
        ));
        assert!(matches!(
            data(json!({"code":403})),
            Err(Error::Authorization(_))
        ));
        for v in [
            json!({"data":[]}),
            json!({"code":0}),
            json!({"code":0,"data":null}),
        ] {
            assert!(matches!(data(v), Err(Error::Schema(_))));
        }
    }

    #[test]
    fn counts_do_not_fabricate_zeros_or_merge_identities() {
        let c =
            TaskCounts::parse(Ok(json!({"count":0})), Ok(json!({"a":7})), Ok(json!(-1))).unwrap();
        assert_eq!(c.todos.value(), Some(&0));
        assert_eq!(c.by_app.value().unwrap().get("a"), Some(&7));
        assert!(c.other.error().is_some());
        assert!(matches!(
            TaskCounts::parse(Ok(json!({})), Err(Error::Identity), Ok(json!(1))),
            Err(Error::Identity)
        ));
    }

    #[test]
    fn history_preserves_server_totals_and_rejects_ambiguous_arrays() {
        let mut raw = json!({"pageData":{"records":[],"pageIndex":3,"pageSize":10,"totalCount":11,"totalPages":2}});
        let page = MessageHistory::parse(raw.clone()).unwrap();
        assert_eq!(
            (
                page.page_index,
                page.page_size,
                page.total_count,
                page.total_pages
            ),
            (3, 10, 11, 2)
        );
        assert!(page.records.is_empty());
        raw["pageData"]["extra"] = json!([]);
        assert!(MessageHistory::parse(raw.clone()).is_err());
        raw["pageData"]["extra"] = Value::Null;
        raw["pageData"]["totalCount"] = json!(-1);
        assert!(MessageHistory::parse(raw).is_err());
    }
}
