use std::sync::Arc;
use std::time::Duration;

use proto::{NodesResponse, Protocol, RequestAdvice, RouteResponse, ServiceInstance};
use reqwest::{Client, StatusCode, header};
use tokio::sync::RwLock;
use tracing::{debug, warn};
use url::Url;

use crate::auth::{self, CaptchaChallenge, LoginOutcome};
use crate::cache::RouterCache;
use crate::config::CharonConfig;
use crate::error::CharonError;
use crate::transport::direct::send_direct;
use crate::transport::webvpn::{encode_webvpn_url, send_via_webvpn};
use crate::transport::{CharonRequest, CharonResponse};

/// Charon 核心客户端（v0.0.0：Atlas 路由 + 缓存/冷却 + 自动直连/WebVPN + 显式直连与显式 WebVPN）
#[derive(Clone)]
pub struct CharonClient {
    config: CharonConfig,
    atlas_url: Arc<RwLock<String>>,
    atlas_secret: Arc<RwLock<String>>,
    http: Client,
    direct_http: Client,
    cache: RouterCache,
    webvpn_cookie: Arc<RwLock<Option<String>>>,
}

impl CharonClient {
    pub fn new(config: CharonConfig) -> Result<Self, CharonError> {
        let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        let http = Client::builder()
            .cookie_store(true)
            .connect_timeout(Duration::from_secs(5))
            .user_agent(ua)
            .build()?;

        // 校内直连客户端显式禁用系统代理（防止 Clash/Surge 劫持 10.x.x.x 内网直连）
        let direct_http = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .user_agent(ua)
            .build()?;

        let cache = RouterCache::new(config.route_cache_ttl, config.direct_fail_cooldown);
        let atlas_url = Arc::new(RwLock::new(
            config.atlas_url.trim().trim_end_matches('/').to_string(),
        ));
        let atlas_secret = Arc::new(RwLock::new(match config.atlas_secret.trim() {
            "" => proto::default_atlas_header(),
            value => value.to_owned(),
        }));
        Ok(Self {
            config,
            atlas_url,
            atlas_secret,
            http,
            direct_http,
            cache,
            webvpn_cookie: Arc::new(RwLock::new(None)),
        })
    }

    pub fn config(&self) -> &CharonConfig {
        &self.config
    }

    /// 运行时热更新 Atlas 控制面地址并清空旧路由缓存
    pub async fn set_atlas_url(&self, url: &str) {
        let cleaned = url.trim().trim_end_matches('/').to_string();
        if !cleaned.is_empty() {
            *self.atlas_url.write().await = cleaned;
            self.cache.invalidate_all().await;
        }
    }

    pub async fn atlas_url(&self) -> String {
        self.atlas_url.read().await.clone()
    }

    /// 运行时热更新 Atlas 内部识别请求头值（`X-XJTU-Atlas-Secret`）
    pub async fn set_atlas_secret(&self, secret: &str) {
        *self.atlas_secret.write().await = match secret.trim() {
            "" => proto::default_atlas_header(),
            value => value.to_owned(),
        };
        self.cache.invalidate_all().await;
    }

    pub async fn atlas_secret(&self) -> String {
        self.atlas_secret.read().await.clone()
    }

    /// 使用西交 NetID + 密码登录统一身份认证并换取 WebVPN 会话
    pub async fn login_webvpn(
        &self,
        username: &str,
        password: &str,
    ) -> Result<String, CharonError> {
        auth::login_webvpn(&self.http, &self.config.webvpn_origin, username, password).await
    }

    /// 交互式登录（支持 CAS 图形验证码二次提交）
    pub async fn login_webvpn_interactive(
        &self,
        username: &str,
        password: &str,
        challenge: Option<&CaptchaChallenge>,
        captcha_code: &str,
    ) -> Result<LoginOutcome, CharonError> {
        auth::login_webvpn_interactive(
            &self.http,
            &self.config.webvpn_origin,
            username,
            password,
            challenge,
            captcha_code,
        )
        .await
    }

    /// 刷新 CAS 图形验证码图片
    pub async fn refresh_captcha_image(
        &self,
        challenge: &CaptchaChallenge,
    ) -> Result<Vec<u8>, CharonError> {
        auth::refresh_captcha_image(&self.http, challenge).await
    }

    /// 校验当前客户端是否已持有有效 WebVPN 登录态
    pub async fn verify_webvpn(&self) -> Result<String, CharonError> {
        auth::verify_webvpn_session(&self.http, &self.config.webvpn_origin).await
    }

    /// 注入交大 WebVPN 会话 Cookie（如 `wengine_vpn_ticketwebvpn_xjtu_edu_cn=...`）
    pub async fn set_webvpn_cookie(&self, cookie: Option<String>) {
        let mut guard = self.webvpn_cookie.write().await;
        *guard = cookie.and_then(|c| {
            let trimmed = c.trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        });
    }

    /// 手动清空路由缓存与直连冷却状态（网络切换时调用）
    pub async fn invalidate_cache(&self) {
        self.cache.invalidate_all().await;
    }

    /// 是否处于校内直连失败冷却期
    pub async fn is_direct_cooled_down(&self) -> bool {
        self.cache.is_direct_cooled_down().await
    }

    /// 向 Atlas 查询指定服务的路由（带短期缓存）
    pub async fn resolve_route(&self, service_name: &str) -> Result<RouteResponse, CharonError> {
        if let Some(cached) = self.cache.get_route(&self.config.group, service_name).await {
            return Ok(cached);
        }

        let base = self.atlas_url.read().await.clone();
        let mut url = Url::parse(&format!("{base}{}", proto::PATH_ROUTE))
            .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;

        url.query_pairs_mut()
            .append_pair("group", &self.config.group)
            .append_pair("service", service_name);

        let secret = self.atlas_secret.read().await.clone();
        let mut req = self.http.get(url.clone()).timeout(Duration::from_secs(5));
        if !secret.is_empty() {
            req = req.header(proto::HEADER_ATLAS_SECRET, secret);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CharonError::AtlasQuery(format!("{url}: {e}")))?
            .error_for_status()
            .map_err(|e| CharonError::AtlasQuery(format!("{url}: {e}")))?
            .json::<RouteResponse>()
            .await
            .map_err(|e| CharonError::AtlasQuery(format!("解析路由响应失败: {e}")))?;

        self.cache
            .put_route(&self.config.group, service_name, resp.clone())
            .await;

        Ok(resp)
    }

    /// 为指定实例与相对路径拼出完整访问 URL（同时可转换为 WebVPN URL）
    pub fn instance_url(instance: &ServiceInstance, path: &str) -> String {
        let base = instance.base_url();
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }

    /// 将任意校内 HTTP/HTTPS URL 编码为交大 WebVPN URL
    pub fn webvpn_url(&self, target_url: &str) -> Result<Url, CharonError> {
        let parsed = Url::parse(target_url).map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
        encode_webvpn_url(&parsed, &self.config.webvpn_origin)
    }

    /// 自动模式：查 Atlas -> 优先校内直连（短超时）-> 全部失败触发直连冷却并自动降级 WebVPN
    pub async fn request_auto(
        &self,
        service_name: &str,
        req: CharonRequest,
    ) -> Result<CharonResponse, CharonError> {
        let route = self.resolve_route(service_name).await?;
        let http_instances: Vec<&ServiceInstance> = route
            .instances
            .iter()
            .filter(|inst| matches!(inst.protocol, Protocol::Http | Protocol::Https))
            .collect();

        if http_instances.is_empty() {
            return Err(CharonError::NoHealthyInstances {
                group: route.group.into_inner(),
                service: service_name.to_string(),
            });
        }

        let try_direct = route.request_advice == RequestAdvice::Direct
            && !self.cache.is_direct_cooled_down().await;

        if try_direct {
            for inst in &http_instances {
                let target = Self::instance_url(inst, &req.path);
                debug!(
                    service = service_name,
                    node_id = %inst.node_id,
                    target = %target,
                    "尝试校内直连"
                );
                match send_direct(
                    &self.direct_http,
                    &target,
                    &req,
                    self.config.direct_timeout,
                    Some(inst.node_id.to_string()),
                )
                .await
                {
                    Ok(resp) => return Ok(resp),
                    Err(err) => {
                        warn!(
                            service = service_name,
                            node_id = %inst.node_id,
                            error = %err,
                            "校内直连失败，尝试下一节点或降级 WebVPN"
                        );
                    }
                }
            }
            self.cache.trigger_direct_cooldown().await;
        }

        let primary = http_instances[0];
        let target = Self::instance_url(primary, &req.path);
        let cookie = self.webvpn_cookie.read().await.clone();
        send_via_webvpn(
            &self.http,
            &self.config.webvpn_origin,
            cookie.as_deref(),
            &target,
            &req,
            self.config.webvpn_timeout,
            Some(primary.node_id.to_string()),
        )
        .await
    }

    /// 拉取指定分组的在线节点与服务快照（调用 `GET /api/v1/nodes`，支持 ETag/304）
    pub async fn fetch_nodes(
        &self,
        if_none_match: Option<&str>,
    ) -> Result<Option<(NodesResponse, Option<String>)>, CharonError> {
        let base = self.atlas_url.read().await.clone();
        let secret = self.atlas_secret.read().await.clone();
        let mut url = Url::parse(&format!("{base}{}", proto::PATH_NODES))
            .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;

        url.query_pairs_mut()
            .append_pair("group", &self.config.group);

        let mut req = self.http.get(url.clone()).timeout(Duration::from_secs(5));
        if !secret.is_empty() {
            req = req.header(proto::HEADER_ATLAS_SECRET, secret);
        }
        if let Some(etag) = if_none_match {
            req = req.header(header::IF_NONE_MATCH, etag);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CharonError::AtlasQuery(format!("{url}: {e}")))?;

        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(None);
        }

        let resp = resp
            .error_for_status()
            .map_err(|e| CharonError::AtlasQuery(format!("{url}: {e}")))?;

        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let nodes_resp = resp
            .json::<NodesResponse>()
            .await
            .map_err(|e| CharonError::AtlasQuery(format!("解析节点快照失败: {e}")))?;

        Ok(Some((nodes_resp, etag)))
    }

    /// 针对单个已知实例执行自动路由（校内短超时直连，失败触发冷却并降级 WebVPN）
    pub async fn request_auto_instance(
        &self,
        instance: &ServiceInstance,
        advice: RequestAdvice,
        req: CharonRequest,
    ) -> Result<CharonResponse, CharonError> {
        let target = Self::instance_url(instance, &req.path);
        let try_direct =
            advice == RequestAdvice::Direct && !self.cache.is_direct_cooled_down().await;

        if try_direct {
            match send_direct(
                &self.direct_http,
                &target,
                &req,
                self.config.direct_timeout,
                Some(instance.node_id.to_string()),
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(err) => {
                    warn!(
                        node_id = %instance.node_id,
                        target = %target,
                        error = %err,
                        "节点直连失败，触发冷却并降级 WebVPN"
                    );
                    self.cache.trigger_direct_cooldown().await;
                }
            }
        }

        let cookie = self.webvpn_cookie.read().await.clone();
        send_via_webvpn(
            &self.http,
            &self.config.webvpn_origin,
            cookie.as_deref(),
            &target,
            &req,
            self.config.webvpn_timeout,
            Some(instance.node_id.to_string()),
        )
        .await
    }

    /// 显式直连模式（绝不走 WebVPN）
    pub async fn request_direct(
        &self,
        url: &str,
        req: CharonRequest,
    ) -> Result<CharonResponse, CharonError> {
        let full_url = join_base_and_path(url, &req.path)?;
        send_direct(
            &self.direct_http,
            &full_url,
            &req,
            self.config.webvpn_timeout,
            None,
        )
        .await
    }

    /// 显式 WebVPN 模式（自动改写 URL 并携带 WebVPN Cookie）
    pub async fn request_webvpn(
        &self,
        target_url: &str,
        req: CharonRequest,
    ) -> Result<CharonResponse, CharonError> {
        let full_url = join_base_and_path(target_url, &req.path)?;
        let cookie = self.webvpn_cookie.read().await.clone();
        send_via_webvpn(
            &self.http,
            &self.config.webvpn_origin,
            cookie.as_deref(),
            &full_url,
            &req,
            self.config.webvpn_timeout,
            None,
        )
        .await
    }
}

fn join_base_and_path(base: &str, path: &str) -> Result<String, CharonError> {
    let parsed = Url::parse(base).map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
    if path == "/" && (parsed.path() != "/" || parsed.query().is_some()) {
        return Ok(parsed.to_string());
    }
    let joined = parsed
        .join(path)
        .map_err(|e| CharonError::InvalidUrl(e.to_string()))?;
    Ok(joined.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::RouteChannel;
    use axum::{Json, Router, routing::get};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn auto_mode_direct_success_and_proxy_fallback() {
        // 1. 启动一个模拟校内业务服务
        let svc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let svc_port = svc_listener.local_addr().unwrap().port();
        let svc_app = Router::new().route("/health", get(|| async { "campus-ok" }));
        tokio::spawn(async move {
            let _ = axum::serve(svc_listener, svc_app).await;
        });

        // 2. 启动一个模拟 WebVPN 网关（接收改写后的路径）
        let vpn_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let vpn_port = vpn_listener.local_addr().unwrap().port();
        let vpn_app = Router::new().fallback(get(|| async { "webvpn-ok" }));
        tokio::spawn(async move {
            let _ = axum::serve(vpn_listener, vpn_app).await;
        });

        // 3. 启动一个模拟 Atlas 路由服务（service=direct-svc 返 Direct，service=proxy-svc 返 Proxy）
        let atlas_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let atlas_port = atlas_listener.local_addr().unwrap().port();
        let atlas_app = Router::new().route(
            proto::PATH_ROUTE,
            get(move |axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                let service = q.get("service").cloned().unwrap_or_default();
                let (advice, port) = if service == "dead-svc" {
                    (RequestAdvice::Direct, 1) // 故意不可达端口，触发直连失败冷却 + WebVPN 降级
                } else if service == "proxy-svc" {
                    (RequestAdvice::Proxy, svc_port)
                } else {
                    (RequestAdvice::Direct, svc_port)
                };
                Json(RouteResponse {
                    group: "test".parse().unwrap(),
                    service_name: service.parse().unwrap(),
                    client_ip: "202.117.1.1".parse().unwrap(),
                    request_advice: advice,
                    instances: vec![ServiceInstance {
                        node_id: "orangepi-1".parse().unwrap(),
                        protocol: Protocol::Http,
                        host: "127.0.0.1".parse().unwrap(),
                        port: proto::ServicePort::try_new(port).unwrap(),
                    }],
                })
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(atlas_listener, atlas_app).await;
        });

        let mut cfg = CharonConfig::default()
            .with_atlas_url(format!("http://127.0.0.1:{atlas_port}"))
            .with_group("test");
        cfg.webvpn_origin = format!("http://127.0.0.1:{vpn_port}");
        cfg.direct_timeout = Duration::from_millis(300);

        let client = CharonClient::new(cfg).unwrap();

        // 场景 A：建议 Direct 且校内可达 -> 走直连
        let resp = client
            .request_auto("direct-svc", CharonRequest::get("/health"))
            .await
            .unwrap();
        assert_eq!(resp.channel, RouteChannel::Direct);
        assert_eq!(resp.text_lossy(), "campus-ok");

        // 场景 B：建议 Proxy -> 跳过直连直接走 WebVPN
        let resp_proxy = client
            .request_auto("proxy-svc", CharonRequest::get("/health"))
            .await
            .unwrap();
        assert_eq!(resp_proxy.channel, RouteChannel::WebVpn);
        assert_eq!(resp_proxy.text_lossy(), "webvpn-ok");

        // 场景 C：建议 Direct 但节点直连不通 -> 触发冷却并自动降级 WebVPN
        assert!(!client.is_direct_cooled_down().await);
        let resp_fallback = client
            .request_auto("dead-svc", CharonRequest::get("/health"))
            .await
            .unwrap();
        assert_eq!(resp_fallback.channel, RouteChannel::WebVpn);
        assert_eq!(resp_fallback.text_lossy(), "webvpn-ok");
        assert!(client.is_direct_cooled_down().await);
    }
}
