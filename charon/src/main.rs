use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use charon::{
    CharonClient, CharonConfig, CharonRequest, DEFAULT_ATLAS_URL, DEFAULT_WEBVPN_ORIGIN,
    decode_webvpn_url, encode_webvpn_url,
};
use clap::{Parser, Subcommand, ValueEnum};
use proto::Protocol;
use tokio::net::TcpListener;
use tracing::info;
use url::Url;

const BANNER: &str = r#"
   ________  _____    ____  ____  _   __
  / ____/ / / /   |  / __ \/ __ \/ | / /
 / /   / /_/ / /| | / /_/ / / / /  |/ /
/ /___/ __  / ___ |/ _, _/ /_/ / /|  /
\____/_/ /_/_/  |_/_/ |_|\____/_/ |_/
"#;

#[derive(Parser, Debug)]
#[command(
    name = "charon",
    version,
    about = "XJTU Olympus smart campus/WebVPN ferry client & headless proxy"
)]
struct Cli {
    /// Atlas 控制面地址
    #[arg(long, default_value = DEFAULT_ATLAS_URL, global = true)]
    atlas: String,

    /// 服务分组名（默认 "test"，生产香橙派为 "prod"）
    #[arg(short, long, default_value = proto::DEFAULT_GROUP, global = true)]
    group: String,

    /// 交大 WebVPN 网关地址
    #[arg(long, default_value = DEFAULT_WEBVPN_ORIGIN, global = true)]
    webvpn: String,

    /// 校内直连探测超时（毫秒）
    #[arg(long, default_value_t = 800, global = true)]
    direct_timeout_ms: u64,

    /// 可选：交大 WebVPN 会话 Cookie（也可用环境变量 CHARON_WEBVPN_COOKIE）
    #[arg(long, global = true)]
    cookie: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 查询 Atlas 路由建议、可用实例及对应的 WebVPN 映射地址
    Route {
        /// 服务逻辑名，如 community-api
        service: String,
    },
    /// 交大 WebVPN URL 编码或解码（AES-128-CFB）
    VpnUrl {
        /// 原始校内 URL（或搭配 --decode 传入 WebVPN URL）
        url: String,
        /// 将 WebVPN URL 还原为原始校内 URL
        #[arg(long)]
        decode: bool,
    },
    /// 发起一次测试请求，验证直连 / 自动降级 / 显式 WebVPN
    Request {
        /// 服务名（auto 模式）或完整目标 URL（direct / webvpn 模式）
        target: String,
        /// 相对路径（如 /health），默认 /
        #[arg(default_value = "/")]
        path: String,
        /// 路由模式：auto | direct | webvpn
        #[arg(short, long, value_enum, default_value_t = RequestMode::Auto)]
        mode: RequestMode,
    },
    /// 启动无界面本地反向摆渡服务：http://<listen>/<service>/<path>
    Proxy {
        /// 本地监听地址
        #[arg(short, long, default_value = "127.0.0.1:10800")]
        listen: String,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum RequestMode {
    Auto,
    Direct,
    Webvpn,
}

fn print_banner(listen: &str, atlas: &str, group: &str) {
    println!(
        "\x1b[35m{BANNER}\x1b[0m :: XJTU Olympus ::  \x1b[36m(charon v{})\x1b[0m",
        env!("CARGO_PKG_VERSION")
    );
    println!("  Proxy: http://{listen}/<service>/<path>  |  Atlas: {atlas}  |  Group: {group}\n");
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "charon=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let mut cfg = CharonConfig::default()
        .with_atlas_url(&cli.atlas)
        .with_group(&cli.group);
    cfg.webvpn_origin = cli.webvpn.trim().trim_end_matches('/').to_string();
    cfg.direct_timeout = Duration::from_millis(cli.direct_timeout_ms);

    let client = CharonClient::new(cfg)?;
    let cookie = cli
        .cookie
        .clone()
        .or_else(|| std::env::var("CHARON_WEBVPN_COOKIE").ok());
    if cookie.is_some() {
        client.set_webvpn_cookie(cookie).await;
    }

    match cli.command {
        Command::VpnUrl { url, decode } => {
            let parsed = Url::parse(&url).with_context(|| format!("无效 URL: {url}"))?;
            let out = if decode {
                decode_webvpn_url(&parsed, &client.config().webvpn_origin)?
            } else {
                encode_webvpn_url(&parsed, &client.config().webvpn_origin)?
            };
            println!("{out}");
        }
        Command::Route { service } => {
            let route = client.resolve_route(&service).await?;
            println!("group:          {}", route.group);
            println!("service:        {}", route.service_name);
            println!("client_ip:      {}", route.client_ip);
            println!("request_advice: {:?}", route.request_advice);
            println!("instances ({}):", route.instances.len());
            for inst in &route.instances {
                let base = inst.base_url();
                if matches!(inst.protocol, Protocol::Http | Protocol::Https) {
                    let vpn = client
                        .webvpn_url(&base)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|e| format!("(error: {e})"));
                    println!("  - {}  {}  |  webvpn: {}", inst.node_id, base, vpn);
                } else {
                    println!("  - {}  {}  (非 HTTP 协议)", inst.node_id, base);
                }
            }
        }
        Command::Request { target, path, mode } => {
            let req = CharonRequest::get(path);
            let resp = match mode {
                RequestMode::Auto => client.request_auto(&target, req).await?,
                RequestMode::Direct => client.request_direct(&target, req).await?,
                RequestMode::Webvpn => client.request_webvpn(&target, req).await?,
            };
            println!("channel: {}", resp.channel);
            if let Some(node) = &resp.node_id {
                println!("node_id: {node}");
            }
            println!("target:  {}", resp.target_url);
            println!("status:  {}", resp.status);
            println!("--- body ({} bytes) ---", resp.body.len());
            println!("{}", resp.text_lossy());
        }
        Command::Proxy { listen } => {
            let app = Router::new()
                .route("/{service}", axum::routing::any(proxy_root))
                .route("/{service}/{*rest}", axum::routing::any(proxy_path))
                .with_state(client);

            let listener = TcpListener::bind(&listen)
                .await
                .with_context(|| format!("监听地址绑定失败: {listen}"))?;

            print_banner(&listen, &cli.atlas, &cli.group);
            info!(listen = %listen, "charon 本地摆渡代理已启动");

            axum::serve(listener, app)
                .await
                .context("charon 本地代理异常退出")?;
        }
    }

    Ok(())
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
