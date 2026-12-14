mod handlers;

use std::sync::Arc;

use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};

use crate::client_ip::CampusClassifier;
use crate::registry::ServiceRegistry;

#[derive(Clone)]
pub struct AppState {
    pub registry: ServiceRegistry,
    pub classifier: CampusClassifier,
    pub atlas_secret: Arc<str>,
    pub ttl: u64,
    pub trust_proxy_headers: bool,
}

/// 中间件：在解析请求体之前统一校验 X-XJTU-Atlas-Secret
async fn require_secret(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let provided = req
        .headers()
        .get(proto::HEADER_ATLAS_SECRET)
        .and_then(|v| v.to_str().ok());

    if provided == Some(state.atlas_secret.as_ref()) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route(proto::PATH_HEARTBEAT, post(handlers::handle_heartbeat))
        .route(proto::PATH_DEREGISTER, post(handlers::handle_deregister))
        .route(proto::PATH_NODES, get(handlers::handle_nodes))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_secret));

    let public = Router::new().route(proto::PATH_ROUTE, get(handlers::handle_route));

    public.merge(protected).with_state(state)
}
