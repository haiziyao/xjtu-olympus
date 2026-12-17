mod client_ip;
mod config;
mod error;
mod http;
mod registry;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

use crate::config::AtlasConfig;
use crate::http::{AppState, build_router};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let cfg = AtlasConfig::from_path(&cli.config)?;

    let listener = TcpListener::bind(cfg.listen_address)
        .await
        .with_context(|| format!("监听地址绑定失败: {}", cfg.listen_address))?;

    let state = AppState::new(&cfg);
    state.registry.spawn_eviction_task(cfg.evict_interval);
    let app = build_router(state);

    print_banner(&cfg);
    info!(listen = %cfg.listen_address, ttl = cfg.ttl, "atlas 已启动");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .context("HTTP 服务异常退出")
}

#[derive(Parser, Debug)]
#[command(name = "atlas", about = "XJTU Olympus cloud service registry")]
struct Cli {
    /// 配置文件路径
    #[arg(short, long, default_value = "atlas.toml")]
    config: PathBuf,
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "atlas=info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

const BANNER: &str = r#"
    ___    ________  __       ___    _____
   /   |  /_  __/   / /      /   |  / ___/
  / /| |   / /     / /      / /| |  \__ \
 / ___ |  / /     / /___   / ___ | ___/ /
/_/  |_| /_/     /_____/  /_/  |_|/____/
"#;

fn print_banner(cfg: &AtlasConfig) {
    println!(
        "\x1b[36m{BANNER}\x1b[0m :: XJTU Olympus ::  \x1b[33m(atlas v{})\x1b[0m",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "  Listen: http://{}  |  Dashboard: http://{}/  |  TTL: {}s  |  Proxy headers: {}\n",
        cfg.listen_address, cfg.listen_address, cfg.ttl, cfg.trust_proxy_headers
    );
}
