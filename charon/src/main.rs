use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result};
use charon::{
    AtlasSyncer, CharonClient, CharonConfig, CharonRequest, DEFAULT_ATLAS_URL, DEFAULT_DNS_PORT,
    DEFAULT_DNS_ZONE, DEFAULT_HTTP_PORT, DEFAULT_WEBVPN_ORIGIN, DynamicDnsRegistry,
    PrivateDnsServer, build_ferry_router, decode_webvpn_url, encode_webvpn_url, platform,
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
    about = "XJTU Olympus two-layer private Split DNS & smart campus/WebVPN ferry"
)]
struct Cli {
    /// Atlas 控制面地址
    #[arg(long, default_value = DEFAULT_ATLAS_URL, global = true)]
    atlas: String,

    /// 服务分组名（默认 "prod" 对齐线上香橙派，调试可传 "test"）
    #[arg(short, long, default_value = "prod", global = true)]
    group: String,

    /// 私有 DNS 命名空间（默认 "hub.xjtu.cn"，开发可改为 "hub.olympus.test"）
    #[arg(long, default_value = DEFAULT_DNS_ZONE, global = true)]
    zone: String,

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
    /// 启动完整两层服务：Layer 1 私有 DNS (UDP) + Layer 2 按 Host 透明摆渡路由 (HTTP)
    Daemon {
        /// 本地私有 DNS UDP 端口
        #[arg(long, default_value_t = DEFAULT_DNS_PORT)]
        dns_port: u16,
        /// 本地 Host 摆渡 HTTP 监听地址（默认 127.0.0.1:8080，与香橙派端口对齐）
        #[arg(short, long, default_value_t = format!("127.0.0.1:{DEFAULT_HTTP_PORT}"))]
        listen: String,
    },
    /// 管理系统局部 Split DNS 配置（仅接管指定私有后缀，绝不碰全局 DNS）
    Dns {
        #[command(subcommand)]
        action: DnsAction,
    },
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
}

#[derive(Subcommand, Debug)]
enum DnsAction {
    /// 查看当前系统 Split DNS 状态
    Status,
    /// 安装仅接管私有后缀的局部 Split DNS 规则（macOS: /etc/resolver/<zone>）
    Install {
        #[arg(long, default_value_t = DEFAULT_DNS_PORT)]
        port: u16,
    },
    /// 清理 Charon 托管的局部 Split DNS 规则（幂等安全）
    Cleanup,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum RequestMode {
    Auto,
    Direct,
    Webvpn,
}

fn print_banner(zone: &str, dns_port: u16, listen: &str, atlas: &str, group: &str) {
    println!(
        "\x1b[35m{BANNER}\x1b[0m :: XJTU Olympus ::  \x1b[36m(charon v{})\x1b[0m",
        env!("CARGO_PKG_VERSION")
    );
    println!("  Layer 1 Private DNS : udp://127.0.0.1:{dns_port}  (*.{zone})");
    println!("  Layer 2 Host Ferry  : http://{listen}  (e.g. http://orangepi-1.{zone}:8080/health)");
    println!("  Atlas Control Plane : {atlas}  (group: {group})\n");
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
        .with_group(&cli.group)
        .with_dns_zone(&cli.zone);
    cfg.webvpn_origin = cli.webvpn.trim().trim_end_matches('/').to_string();
    cfg.direct_timeout = Duration::from_millis(cli.direct_timeout_ms);

    let client = CharonClient::new(cfg.clone())?;
    let cookie = cli
        .cookie
        .clone()
        .or_else(|| std::env::var("CHARON_WEBVPN_COOKIE").ok());
    if cookie.is_some() {
        client.set_webvpn_cookie(cookie).await;
    }

    match cli.command {
        Command::Dns { action } => match action {
            DnsAction::Status => {
                let st = platform::split_dns_status(&cfg.dns.zone)?;
                println!("backend:   {}", st.backend);
                println!("zone:      {}", st.zone);
                println!("installed: {}", st.installed);
                println!("managed:   {}", st.managed_by_charon);
                println!("detail:    {}", st.detail);
            }
            DnsAction::Install { port } => {
                platform::install_split_dns(&cfg.dns.zone, Ipv4Addr::LOCALHOST, port, false)?;
                println!(
                    "已安装局部 Split DNS：*.{} -> 127.0.0.1:{port}",
                    cfg.dns.zone
                );
            }
            DnsAction::Cleanup => {
                platform::cleanup_split_dns(&cfg.dns.zone, false)?;
                println!("已清理 Charon 托管的局部 Split DNS：*.{}", cfg.dns.zone);
            }
        },
        Command::Daemon { dns_port, listen } => {
            let registry =
                DynamicDnsRegistry::new(&cfg.dns.zone, cfg.dns.ferry_ip, cfg.dns.stale_grace);
            let syncer = AtlasSyncer::new(client.clone(), registry.clone(), cfg.dns.sync_interval);
            syncer.sync_once(true).await;

            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
            tokio::spawn(syncer.run_until_shutdown(shutdown_rx.clone()));

            let dns_server = PrivateDnsServer::new(
                SocketAddr::from((cfg.dns.listen_ip, dns_port)),
                cfg.dns.record_ttl_secs,
                registry.clone(),
                client.clone(),
            );
            tokio::spawn(async move {
                if let Err(err) = dns_server.run_until_shutdown(shutdown_rx).await {
                    tracing::error!(error = %err, "私有 DNS 服务异常退出");
                }
            });

            let app = build_ferry_router(client, registry);
            let listener = TcpListener::bind(&listen)
                .await
                .with_context(|| format!("监听地址绑定失败: {listen}"))?;

            print_banner(&cfg.dns.zone, dns_port, &listen, &cli.atlas, &cli.group);
            info!(listen = %listen, dns_port, zone = %cfg.dns.zone, "charon 两层摆渡服务已启动");

            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    let _ = shutdown_tx.send(true);
                })
                .await
                .context("charon 本地代理异常退出")?;
        }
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
    }

    Ok(())
}
