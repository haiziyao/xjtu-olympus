use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use proto::{
    CatalogResponse, DeregisterRequest, DeregisterResponse, HeartbeatRequest, HeartbeatResponse,
    NodesResponse, RouteResponse,
};
use serde::Deserialize;

use crate::client_ip::extract_client_ip;
use crate::http::AppState;

#[derive(Deserialize)]
pub struct RouteQuery {
    pub service: String,
    #[serde(default = "proto::default_group")]
    pub group: String,
}

#[derive(Deserialize)]
pub struct NodesQuery {
    pub group: Option<String>,
}

#[derive(Deserialize)]
pub struct CatalogQuery {
    #[serde(default = "proto::default_group")]
    pub group: String,
}

/// 1. POST /api/v1/heartbeat（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_heartbeat(
    State(state): State<AppState>,
    Json(req): Json<HeartbeatRequest>,
) -> Json<HeartbeatResponse> {
    state.registry.upsert_heartbeat(req).await;
    Json(HeartbeatResponse {
        ok: true,
        ttl: state.ttl,
    })
}

/// 2. POST /api/v1/deregister（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_deregister(
    State(state): State<AppState>,
    Json(req): Json<DeregisterRequest>,
) -> Json<DeregisterResponse> {
    let ok = state.registry.deregister(&(req.group, req.node_id)).await;
    Json(DeregisterResponse { ok })
}

/// 3. GET /api/v1/route?service=xxx&group=test（公开接口）
pub async fn handle_route(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<RouteQuery>,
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
        client_ip: client_ip.to_string(),
        request_advice,
        instances,
    })
}

/// 4. GET /api/v1/nodes?group=xxx（由中间件校验 X-XJTU-Atlas-Secret）
pub async fn handle_nodes(
    State(state): State<AppState>,
    Query(query): Query<NodesQuery>,
) -> Json<NodesResponse> {
    let nodes = state.registry.list_nodes(query.group.as_deref()).await;
    Json(NodesResponse { nodes })
}

/// 5. GET /api/v1/catalog?group=test（面向 Charon 的公开只读目录同步接口，支持 ETag/304）
pub async fn handle_catalog(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<CatalogQuery>,
) -> Response {
    let client_ip = extract_client_ip(&headers, peer_addr, state.trust_proxy_headers);
    let request_advice = state.classifier.advice(client_ip);
    let (revision, nodes) = state.registry.catalog(&query.group).await;

    let etag = format!("\"rev-{}-{:?}-{}\"", revision, request_advice, client_ip);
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

    let payload = CatalogResponse {
        group: query.group,
        revision,
        client_ip: client_ip.to_string(),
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
