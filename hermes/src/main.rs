mod config;
mod network;
mod reporter;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tracing::info;

use crate::config::HermesConfig;
use crate::reporter::HeartbeatReporter;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let cfg = HermesConfig::from_path(&cli.config)?;
    print_banner(&cfg);

    let reporter = HeartbeatReporter::new(cfg)?;
    info!("hermes 守护进程已启动");
    reporter.run_until_shutdown().await;
    info!("hermes 已退出");

    Ok(())
}

#[derive(Parser, Debug)]
#[command(name = "hermes", about = "XJTU Olympus campus node daemon")]
struct Cli {
    /// 配置文件路径
    #[arg(short, long, default_value = "hermes.toml")]
    config: PathBuf,
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "hermes=info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

const BANNER: &str = r#"
    __  ____________  __  _______________
   / / / / ____/ __ \/  |/  / ____/ ____/
  / /_/ / __/ / /_/ / /|_/ / __/  \__ \
 / __  / /___/ _, _/ /  / / /___ ___/ /
/_/ /_/_____/_/ |_/_/  /_/_____//____/
"#;

fn print_banner(cfg: &HermesConfig) {
    println!(
        "\x1b[33m{BANNER}\x1b[0m :: XJTU Olympus ::  \x1b[36m(hermes v{})\x1b[0m",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "  Node: {}/{}  |  Atlas: {}  |  Interval: {}s  |  Services: {}\n",
        cfg.group,
        cfg.node_id,
        cfg.atlas_url.origin().ascii_serialization(),
        cfg.heartbeat_interval,
        cfg.services.len()
    );
}
