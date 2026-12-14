use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use proto::NodeSummary;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::http::AppState;
use crate::http::handlers::NodesQuery;

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const SESSION_COOKIE_NAME: &str = "atlas_session";
const SESSION_TTL: Duration = Duration::from_secs(24 * 3600);

/// 内存 Web 会话存储（支持自研登录页，不依赖浏览器原生 Basic Auth 弹窗）
#[derive(Clone, Default)]
pub struct WebSessionStore {
    sessions: Arc<RwLock<HashMap<String, Instant>>>,
}

impl WebSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn create(&self) -> String {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        let expires = Instant::now() + SESSION_TTL;

        let mut map = self.sessions.write().await;
        let now = Instant::now();
        map.retain(|_, exp| *exp > now);
        map.insert(token.clone(), expires);
        token
    }

    pub async fn verify(&self, token: &str) -> bool {
        let now = Instant::now();
        let map = self.sessions.read().await;
        map.get(token).is_some_and(|exp| *exp > now)
    }

    pub async fn revoke(&self, token: &str) {
        self.sessions.write().await.remove(token);
    }
}

#[derive(Deserialize)]
pub struct WebLoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct WebStatusResponse {
    pub ttl: u64,
    pub nodes: Vec<NodeSummary>,
}

fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some(token) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}="))
                && !token.is_empty()
            {
                return Some(token.to_string());
            }
        }
    }
    None
}

/// 中间件：校验 Web 面板 `atlas_session` Cookie（未登录返回 JSON 401，绝不发 WWW-Authenticate 触发浏览器弹窗）
pub async fn require_web_session(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(token) = extract_session_cookie(req.headers())
        && state.web_sessions.verify(&token).await
    {
        return next.run(req).await;
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized" })),
    )
        .into_response()
}

/// GET / — 直接返回前端单页（前端根据 /api/v1/web/status 决定展示自研登录卡片还是监控看板）
pub async fn handle_dashboard() -> Html<&'static str> {
    Html(DASHBOARD_HTML)
}

/// POST /api/v1/web/login — 自研登录接口，校验账密后下发 HttpOnly Session Cookie
pub async fn handle_web_login(
    State(state): State<AppState>,
    Json(req): Json<WebLoginRequest>,
) -> Response {
    if req.username.trim() != state.web_username.as_ref()
        || req.password != state.web_password.as_ref()
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "用户名或密码错误" })),
        )
            .into_response();
    }

    let token = state.web_sessions.create().await;
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}",
        SESSION_TTL.as_secs()
    );
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

/// POST /api/v1/web/logout — 注销当前会话并清除 Cookie
pub async fn handle_web_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = extract_session_cookie(&headers) {
        state.web_sessions.revoke(&token).await;
    }
    let clear_cookie = format!(
        "{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"
    );
    let mut resp = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

/// GET /api/v1/web/status — 供 Web 页面定时轮询的节点与 TTL 状态接口（需有效 Session Cookie）
pub async fn handle_web_status(
    State(state): State<AppState>,
    Query(query): Query<NodesQuery>,
) -> Json<WebStatusResponse> {
    let nodes = state.registry.list_nodes(query.group.as_deref()).await;
    Json(WebStatusResponse {
        ttl: state.ttl,
        nodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_store_lifecycle_and_cookie_extract() {
        let store = WebSessionStore::new();
        let token = store.create().await;
        assert_eq!(token.len(), 64);
        assert!(store.verify(&token).await);

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("foo=bar; {SESSION_COOKIE_NAME}={token}; theme=dark"))
                .unwrap(),
        );
        assert_eq!(extract_session_cookie(&headers).as_deref(), Some(token.as_str()));

        store.revoke(&token).await;
        assert!(!store.verify(&token).await);
    }
}
