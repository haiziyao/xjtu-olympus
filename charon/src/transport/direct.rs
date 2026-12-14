use std::time::Duration;

use reqwest::Client;

use crate::error::CharonError;
use crate::transport::{CharonRequest, CharonResponse, RouteChannel};

/// 执行一次直连 HTTP/HTTPS 请求
pub async fn send_direct(
    client: &Client,
    url: &str,
    req: &CharonRequest,
    timeout: Duration,
    node_id: Option<String>,
) -> Result<CharonResponse, CharonError> {
    let mut builder = client.request(req.method.clone(), url).timeout(timeout);

    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(body) = &req.body {
        builder = builder.body(body.clone());
    }

    let resp = builder
        .send()
        .await
        .map_err(|e| CharonError::DirectFailed(format!("{url}: {e}")))?;

    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_string(), val.to_string()))
        })
        .collect();
    let body = resp.bytes().await?.to_vec();

    Ok(CharonResponse {
        status,
        headers,
        body,
        channel: RouteChannel::Direct,
        target_url: url.to_string(),
        node_id,
    })
}
