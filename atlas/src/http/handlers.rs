use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use proto::{
    DeregisterRequest, DeregisterResponse, HeartbeatRequest, HeartbeatResponse, NodesQuery,
    NodesResponse, RouteQuery, RouteResponse,
};

use crate::client_ip::extract_client_ip;
use crate::error::ApiError;
use crate::http::{
    AppState,
    extract::{ApiJson, ApiQuery},
};

/// 1. POST /api/v1/heartbeat（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_heartbeat(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<HeartbeatRequest>,
) -> Result<Json<HeartbeatResponse>, ApiError> {
    req.validate()?;
    state.registry.upsert_heartbeat(req).await;
    Ok(Json(HeartbeatResponse {
        ok: true,
        ttl: state.ttl,
    }))
}

/// 2. POST /api/v1/deregister（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_deregister(
    State(state): State<AppState>,
    ApiJson(req): ApiJson<DeregisterRequest>,
) -> Json<DeregisterResponse> {
    let ok = state.registry.deregister(&(req.group, req.node_id)).await;
    Json(DeregisterResponse { ok })
}

/// 3. GET /api/v1/route?service=xxx&group=test（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_route(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<RouteQuery>,
) -> Json<RouteResponse> {
    let client_ip = extract_client_ip(&headers, peer_addr, state.trust_proxy_headers);
    let request_advice = state.classifier.advice(client_ip);
    let instances = state
        .registry
        .healthy_instances(&query.group, &query.service)
        .await;
    Json(RouteResponse {
        group: query.group,
        service_name: query.service,
        client_ip,
        request_advice,
        instances,
    })
}

/// 4. GET /api/v1/nodes?group=xxx（由中间件校验 X-XJTU-Atlas-Secret，支持 ETag/304，运维观测与 Charon 同步共用）
pub async fn handle_nodes(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<NodesQuery>,
) -> Response {
    let client_ip = extract_client_ip(&headers, peer_addr, state.trust_proxy_headers);
    let request_advice = state.classifier.advice(client_ip);
    let (revision, nodes) = state
        .registry
        .list_nodes_with_revision(query.group.as_ref())
        .await;

    let group_tag = query.group.as_deref().map_or("*", String::as_str);
    let etag = format!("\"rev-{revision}-{group_tag}-{request_advice:?}-{client_ip}\"");
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some(etag.as_str())
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(val) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, val);
        }
        return resp;
    }

    let payload = NodesResponse {
        revision,
        client_ip: Some(client_ip),
        request_advice,
        ttl: state.ttl,
        nodes,
    };

    let mut resp = Json(payload).into_response();
    if let Ok(val) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, val);
    }
    resp
}
