use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};

use crate::client::CharonClient;
use crate::transport::CharonRequest;

/// 构建无界面本地反向摆渡路由：`http://<listen>/<service>/<path>`
pub fn build_proxy_router(client: CharonClient) -> Router {
    Router::new()
        .route("/{service}", axum::routing::any(proxy_root))
        .route("/{service}/{*rest}", axum::routing::any(proxy_path))
        .with_state(client)
}

async fn proxy_root(
    State(client): State<CharonClient>,
    Path(service): Path<String>,
    req: Request,
) -> Response {
    forward_to_service(client, service, String::new(), req).await
}

async fn proxy_path(
    State(client): State<CharonClient>,
    Path((service, rest)): Path<(String, String)>,
    req: Request,
) -> Response {
    forward_to_service(client, service, rest, req).await
}

async fn forward_to_service(
    client: CharonClient,
    service: String,
    rest: String,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let mut path = format!("/{rest}");
    if let Some(q) = parts.uri.query() {
        path.push('?');
        path.push_str(q);
    }

    let body_bytes = match to_bytes(body, 16 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(err) => {
            return (StatusCode::BAD_REQUEST, format!("读取请求体失败: {err}")).into_response();
        }
    };

    let mut charon_req = CharonRequest::new(parts.method, path);
    for (k, v) in &parts.headers {
        let name = k.as_str();
        if name.eq_ignore_ascii_case("host")
            || name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if let Ok(val) = v.to_str() {
            charon_req = charon_req.with_header(name, val);
        }
    }
    if !body_bytes.is_empty() {
        charon_req = charon_req.with_body(body_bytes);
    }

    match client.request_auto(&service, charon_req).await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut builder = Response::builder().status(status);
            if let Ok(ch) = HeaderValue::from_str(&resp.channel.to_string()) {
                builder = builder.header("x-charon-channel", ch);
            }
            if let Some(node) = &resp.node_id
                && let Ok(val) = HeaderValue::from_str(node)
            {
                builder = builder.header("x-charon-node", val);
            }
            for (k, v) in resp.headers {
                if k.eq_ignore_ascii_case("transfer-encoding")
                    || k.eq_ignore_ascii_case("content-length")
                    || k.eq_ignore_ascii_case("connection")
                {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    builder = builder.header(name, val);
                }
            }
            builder
                .body(Body::from(resp.body))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(err) => (StatusCode::BAD_GATEWAY, format!("charon 转发失败: {err}")).into_response(),
    }
}
