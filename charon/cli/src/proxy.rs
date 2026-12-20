use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use proto::RequestAdvice;

use crate::client::CharonClient;
use crate::dns::{DynamicDnsRegistry, HostTarget};
use crate::error::CharonError;
use crate::tls::IsHttps;
use crate::transport::{CharonRequest, CharonResponse, webvpn::restore_webvpn_urls_in_text};

#[derive(Clone)]
struct FerryState {
    client: CharonClient,
    registry: Option<DynamicDnsRegistry>,
}

/// 兼容旧接口：仅启用 `/<service>/<path>` 路径前缀式代理
pub fn build_proxy_router(client: CharonClient) -> Router {
    Router::new()
        .fallback(handle_ferry_request)
        .with_state(FerryState {
            client,
            registry: None,
        })
}

/// Layer 2 完整透明路由：同时支持按 Host 私有域名转发（如 `orangepi-1.hub.xjtu.cn` / `community-api.hub.xjtu.cn`）
/// 以及回环路径前缀转发（`http://127.0.0.1:8080/<service>/<path>`）
pub fn build_ferry_router(client: CharonClient, registry: DynamicDnsRegistry) -> Router {
    Router::new()
        .fallback(handle_ferry_request)
        .with_state(FerryState {
            client,
            registry: Some(registry),
        })
}

async fn handle_ferry_request(State(state): State<FerryState>, req: Request) -> Response {
    let is_https = req.extensions().get::<IsHttps>().is_some_and(|v| v.0);
    let zone_opt = state.registry.as_ref().map(|r| r.zone().to_string());

    // 0. 兜底拦截残余的 WrdVPN 相对路径（例如 /http/77726476...），直接 302 还原到原始地址
    if let Some(p_and_q) = req.uri().path_and_query().map(|pq| pq.as_str()) {
        let mut restored =
            restore_webvpn_urls_in_text(p_and_q, &state.client.config().webvpn_origin);
        if restored != p_and_q
            && (restored.starts_with("http://") || restored.starts_with("https://"))
        {
            if is_https && let Some(z) = &zone_opt {
                restored = upgrade_zone_links_to_https(&restored, z);
            }
            if let Ok(loc) = HeaderValue::from_str(&restored) {
                return Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, loc)
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
        }
    }

    // 同时兼容 HTTP/1.1 的 Host 头与 HTTP/2 的 :authority 伪头
    let raw_host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()))
        .unwrap_or_default();
    let (host_name, host_port) = split_host_port(&raw_host);

    // 1. 优先按 Host 头匹配私有域名（Layer 2 透明路由）
    if let Some(reg) = &state.registry
        && let Some(target) = reg.resolve_host(&host_name, host_port).await
    {
        return match target {
            HostTarget::Apex => render_apex_portal(reg, host_port, is_https).await,
            HostTarget::Service { service_name } => {
                let (charon_req, err) = extract_charon_request(req, None).await;
                if let Some(e) = err {
                    return e;
                }
                match state.client.request_auto(&service_name, charon_req).await {
                    Ok(resp) => to_axum_response(resp, is_https, zone_opt.as_deref()),
                    Err(err) => to_error_response(err),
                }
            }
            HostTarget::Node { instance, .. } => {
                let (charon_req, err) = extract_charon_request(req, None).await;
                if let Some(e) = err {
                    return e;
                }
                let advice = reg
                    .snapshot()
                    .await
                    .map(|s| s.request_advice)
                    .unwrap_or(RequestAdvice::Proxy);
                match state
                    .client
                    .request_auto_instance(&instance, advice, charon_req)
                    .await
                {
                    Ok(resp) => to_axum_response(resp, is_https, zone_opt.as_deref()),
                    Err(err) => to_error_response(err),
                }
            }
        };
    }

    // 浏览器可能仍缓存已下线服务的回环地址，不能把资源路径误当成另一个服务。
    if state
        .registry
        .as_ref()
        .is_some_and(|reg| reg.contains_host(&host_name))
    {
        return StatusCode::NOT_FOUND.into_response();
    }

    // 2. 兜底路径前缀模式：http://127.0.0.1:8080/<service>/<rest>
    let uri_path = req.uri().path().trim_start_matches('/').to_string();
    let Some((service, rest)) = uri_path
        .split_once('/')
        .map(|(s, r)| (s.to_string(), r.to_string()))
        .or_else(|| (!uri_path.is_empty()).then_some((uri_path.clone(), String::new())))
    else {
        if let Some(reg) = &state.registry {
            return render_apex_portal(reg, host_port, is_https).await;
        }
        return (
            StatusCode::OK,
            "Charon ferry proxy is running. Use /<service>/<path> or private DNS domains.",
        )
            .into_response();
    };

    let (charon_req, err) = extract_charon_request(req, Some(rest)).await;
    if let Some(e) = err {
        return e;
    }

    match state.client.request_auto(&service, charon_req).await {
        Ok(resp) => to_axum_response(resp, is_https, zone_opt.as_deref()),
        Err(err) => to_error_response(err),
    }
}

async fn extract_charon_request(
    req: Request,
    override_rest: Option<String>,
) -> (CharonRequest, Option<Response>) {
    let (parts, body) = req.into_parts();
    let mut path = match override_rest {
        Some(rest) => format!("/{rest}"),
        None => parts.uri.path().to_string(),
    };
    if let Some(q) = parts.uri.query() {
        path.push('?');
        path.push_str(q);
    }

    let body_bytes = match to_bytes(body, 16 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(err) => {
            return (
                CharonRequest::get("/"),
                Some((StatusCode::BAD_REQUEST, format!("读取请求体失败: {err}")).into_response()),
            );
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

    (charon_req, None)
}

fn to_axum_response(mut resp: CharonResponse, is_https: bool, zone: Option<&str>) -> Response {
    if is_https && let Some(z) = zone {
        let mut is_text_web = false;
        for (k, v) in &mut resp.headers {
            if k.eq_ignore_ascii_case("location") {
                *v = upgrade_zone_links_to_https(v, z);
            } else if k.eq_ignore_ascii_case("content-type") {
                let ct = v.to_ascii_lowercase();
                if ct.contains("text/html")
                    || ct.contains("application/xhtml")
                    || ct.contains("javascript")
                    || ct.contains("ecmascript")
                    || ct.contains("text/css")
                {
                    is_text_web = true;
                }
            }
        }
        if is_text_web
            && !resp.body.is_empty()
            && let Ok(text) = std::str::from_utf8(&resp.body)
        {
            let upgraded = upgrade_zone_links_to_https(text, z);
            resp.body = upgraded.into_bytes();
        }
    }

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
    if let Ok(target) = HeaderValue::from_str(&resp.target_url) {
        builder = builder.header("x-charon-target", target);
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

/// 当请求经由 HTTPS 443 进入时，把文本里属于私有命名空间的 `http://<zone>` 与 `http://<sub.zone>` 自动升级为 `https://`，
/// 避免站内跳转降级回 HTTP（绝不修改任何其他外部 `http://` 链接）。
pub fn upgrade_zone_links_to_https(text: &str, zone: &str) -> String {
    if !text.contains("http://") || !text.contains(zone) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut cursor = 0usize;

    while let Some(rel) = text[cursor..].find("http://") {
        let start = cursor + rel;
        let host_start = start + "http://".len();
        let host_len = text[host_start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-')
            .count();
        let host = &text[host_start..host_start + host_len];
        let is_zone_host = host.eq_ignore_ascii_case(zone)
            || host
                .to_ascii_lowercase()
                .ends_with(&format!(".{}", zone.to_ascii_lowercase()));

        if is_zone_host {
            out.push_str(&text[cursor..start]);
            out.push_str("https://");
            cursor = host_start;
        } else {
            out.push_str(&text[cursor..host_start]);
            cursor = host_start;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

fn to_error_response(err: CharonError) -> Response {
    match err {
        CharonError::WebVpnAuthRequired => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Charon: 当前处于校外 WebVPN 模式且尚未登录，请先在 Charon GUI 登录西交账号后重试。",
        )
            .into_response(),
        other => (StatusCode::BAD_GATEWAY, format!("Charon 转发失败: {other}")).into_response(),
    }
}

async fn render_apex_portal(
    reg: &DynamicDnsRegistry,
    port: Option<u16>,
    is_https: bool,
) -> Response {
    let zone = reg.zone();
    let scheme = if is_https { "https" } else { "http" };
    let default_port = if is_https { 443 } else { 80 };
    let port_suffix = match port {
        Some(p) if p == default_port => String::new(),
        None => String::new(),
        Some(p) => format!(":{p}"),
    };

    let body = match reg.snapshot().await {
        Some(snap) => {
            let mut service_cards = String::new();
            let mut node_rows = String::new();
            for n in &snap.nodes {
                let node_host = format!("{}.{zone}{port_suffix}", n.node_id);
                node_rows.push_str(&format!(
                    "<li><strong>{}</strong> (<code>{}</code>) → <a href=\"{scheme}://{node_host}/\">{scheme}://{node_host}/</a></li>",
                    n.node_id, n.campus_ip
                ));
                for s in &n.services {
                    if !s.healthy || !matches!(s.protocol, proto::Protocol::Http | proto::Protocol::Https) {
                        continue;
                    }
                    let svc_host = format!("{}.{zone}{port_suffix}", s.service_name);
                    let path = if s.service_name.as_str() == "community-api" {
                        "/health"
                    } else {
                        "/"
                    };
                    service_cards.push_str(&format!(
                        "<a class=\"card\" href=\"{scheme}://{svc_host}{path}\"><div class=\"title\">{}</div><div class=\"url\">{scheme}://{svc_host}{path}</div><div class=\"meta\">{} · {}:{}</div></a>",
                        s.service_name, n.node_id, s.protocol, s.port
                    ));
                }
            }
            let mode_label = match snap.request_advice {
                RequestAdvice::Direct => "校内直连",
                RequestAdvice::Proxy => "WebVPN 校园通道",
            };
            format!(
                "<p class=\"sub\">分组 <code>{}</code> · 出口 <code>{}</code> · 模式 <code>{mode_label}</code></p>\
                 <div class=\"grid\">{service_cards}</div>\
                 <h3>活跃边缘节点</h3><ul>{node_rows}</ul>",
                snap.group, snap.client_ip
            )
        }
        None => "<p class=\"sub\">尚未从 Atlas 同步到任何活跃节点。</p>".to_string(),
    };

    Html(format!(
        r#"<!DOCTYPE html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Charon · {zone}</title>
<style>body{{margin:0;padding:32px 24px;background:#0b1120;color:#eef2ff;font-family:-apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif;line-height:1.6}}
.wrap{{max-width:860px;margin:0 auto}}h1{{margin:0 0 8px;font-size:26px}}.sub{{color:#94a3b8;margin-bottom:24px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(240px,1fr));gap:14px;margin-bottom:28px}}
.card{{display:block;padding:16px;border-radius:14px;background:#141d35;border:1px solid rgba(238,242,255,.1);text-decoration:none;color:inherit;transition:border-color .15s,transform .15s}}
.card:hover{{border-color:#48d9cd;transform:translateY(-2px)}}.title{{font-weight:700;font-size:16px;margin-bottom:4px}}
.url{{font-family:ui-monospace,monospace;font-size:12.5px;color:#48d9cd;word-break:break-all}}.meta{{font-size:12px;color:#94a3b8;margin-top:8px}}
a{{color:#48d9cd}}code{{background:#141d35;padding:2px 6px;border-radius:6px;color:#ffce5d}}</style></head>
<body><div class="wrap"><h1>XJTU Olympus · {zone}</h1>{body}</div></body></html>"#
    ))
    .into_response()
}

fn split_host_port(host_header: &str) -> (String, Option<u16>) {
    let trimmed = host_header.trim();
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return (h.to_ascii_lowercase(), Some(port));
    }
    (trimmed.to_ascii_lowercase(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_only_private_zone_links_to_https() {
        let html = r#"<a href="http://chat.hub.xjtu.cn">Chat</a><a href="http://hub.xjtu.cn/">Root</a><a href="http://example.com/a">Ext</a>"#;
        let upgraded = upgrade_zone_links_to_https(html, "hub.xjtu.cn");
        assert!(upgraded.contains("href=\"https://chat.hub.xjtu.cn\""));
        assert!(upgraded.contains("href=\"https://hub.xjtu.cn/\""));
        assert!(upgraded.contains("href=\"http://example.com/a\""));
    }
}
