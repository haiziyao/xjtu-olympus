use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use proto::NodeSummary;
use serde::Serialize;

use crate::http::AppState;
use crate::http::handlers::NodesQuery;

const DASHBOARD_HTML: &str = include_str!("dashboard.html");

#[derive(Serialize)]
pub struct WebStatusResponse {
    pub ttl: u64,
    pub nodes: Vec<NodeSummary>,
}

/// 将 "username:password" 编码为 HTTP Basic Auth 头值："Basic <base64>"
pub fn encode_basic_auth(username: &str, password: &str) -> String {
    let raw = format!("{username}:{password}");
    format!("Basic {}", base64_encode(raw.as_bytes()))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 中间件：Web 控制台 HTTP Basic Auth 鉴权
pub async fn require_basic_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());

    if provided == Some(state.web_basic_auth.as_ref()) {
        next.run(req).await
    } else {
        let mut resp = (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Atlas Dashboard\""),
        );
        resp
    }
}

/// GET / — 渲染在线节点监控页面
pub async fn handle_dashboard() -> Html<&'static str> {
    Html(DASHBOARD_HTML)
}

/// GET /api/v1/web/status — 供 Web 页面定时轮询的节点与 TTL 状态接口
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

    #[test]
    fn encodes_default_basic_auth_header() {
        assert_eq!(
            encode_basic_auth("atlas", "atlas"),
            "Basic YXRsYXM6YXRsYXM="
        );
        assert_eq!(encode_basic_auth("a", "b"), "Basic YTpi");
        assert_eq!(encode_basic_auth("ab", "cd"), "Basic YWI6Y2Q=");
    }
}
