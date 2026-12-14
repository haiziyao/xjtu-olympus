mod client_ip;
mod config;
mod http;
mod registry;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

use crate::client_ip::CampusClassifier;
use crate::config::AtlasConfig;
use crate::http::{AppState, build_router, web::WebSessionStore};
use crate::registry::ServiceRegistry;



#[derive(Parser, Debug)]
#[command(name = "atlas", about = "XJTU Olympus cloud service registry")]
struct Cli {
    /// 配置文件路径
    #[arg(short, long, default_value = "atlas.toml")]
    config: PathBuf,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "atlas=info".into()),).init();

    let cli = Cli::parse();
    let cfg = AtlasConfig::from_path(&cli.config)?;
    let campus_nets = cfg.parse_campus_nets()?;

    let registry = ServiceRegistry::new(Duration::from_secs(cfg.ttl));
    let classifier = CampusClassifier::new(campus_nets);

    let evict_registry = registry.clone();
    let evict_secs = cfg.evict_interval;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(evict_secs));
        loop {
            ticker.tick().await;
            let evicted = evict_registry.evict_expired().await;
            if evicted > 0 {info!(evicted, "已清理过期节点");}
        }
    });


    let state = AppState {
        registry,
        classifier,
        atlas_secret: Arc::from(cfg.atlas_secret.as_str()),
        web_username: Arc::from(cfg.web_username.as_str()),
        web_password: Arc::from(cfg.web_password.as_str()),
        web_sessions: WebSessionStore::new(),
        ttl: cfg.ttl,
        trust_proxy_headers: cfg.trust_proxy_headers,
    };
    let app = build_router(state);

    let listener = TcpListener::bind(&cfg.listen_address)
        .await
        .with_context(|| format!("监听地址绑定失败: {}", cfg.listen_address))?;

    print_banner(&cfg);
    info!(listen = %cfg.listen_address, ttl = cfg.ttl, "atlas 已启动");

    axum::serve(listener,app.into_make_service_with_connect_info::<SocketAddr>())
        .await.context("HTTP 服务异常退出")?;

    Ok(())
}


const BANNER: &str = r#"
    ___    ________  __       ___    _____
   /   |  /_  __/   / /      /   |  / ___/
  / /| |   / /     / /      / /| |  \__ \
 / ___ |  / /     / /___   / ___ | ___/ /
/_/  |_| /_/     /_____/  /_/  |_|/____/
"#;

fn print_banner(cfg: &AtlasConfig) {
    println!("\x1b[36m{BANNER}\x1b[0m :: XJTU Olympus ::  \x1b[33m(atlas v{})\x1b[0m", env!("CARGO_PKG_VERSION"));
    println!(
        "  Listen: http://{}  |  Dashboard: http://{}/  |  TTL: {}s  |  Proxy headers: {}\n",
        cfg.listen_address, cfg.listen_address, cfg.ttl, cfg.trust_proxy_headers
    );
}