use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use charon::{
    AtlasSyncer, CharonClient, CharonConfig, CharonRequest, DEFAULT_ATLAS_URL, DEFAULT_DNS_PORT,
    DEFAULT_DNS_ZONE, DEFAULT_HTTP_PORT, DEFAULT_WEBVPN_ORIGIN, DynamicDnsRegistry,
    PrivateDnsServer, UserConfig, build_ferry_router, decode_webvpn_url, encode_webvpn_url,
    platform, tls, user_config,
};
use clap::{Parser, Subcommand, ValueEnum};
use proto::Protocol;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tracing::{info, warn};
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
    about = "XJTU Olympus headless service & CLI — private Split DNS + smart campus/WebVPN ferry"
)]
struct Cli {
    /// 配置文件路径（默认读取 ~/.config/xjtu-olympus/charon.toml 或 %APPDATA%\\xjtu-olympus\\charon.toml）
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Atlas 控制面地址（覆盖配置文件）
    #[arg(long, global = true)]
    atlas: Option<String>,

    /// Atlas 内部识别请求头值 X-XJTU-Atlas-Secret（也可用配置文件或环境变量 CHARON_ATLAS_SECRET）
    #[arg(long, global = true)]
    atlas_secret: Option<String>,

    /// 服务分组名（默认 "prod"，覆盖配置文件）
    #[arg(short, long, global = true)]
    group: Option<String>,

    /// 私有 DNS 命名空间（默认 "hub.xjtu.cn"，覆盖配置文件）
    #[arg(long, global = true)]
    zone: Option<String>,

    /// 交大 WebVPN 网关地址
    #[arg(long, default_value = DEFAULT_WEBVPN_ORIGIN, global = true)]
    webvpn: String,

    /// 校内直连探测超时（毫秒）
    #[arg(long, default_value_t = 800, global = true)]
    direct_timeout_ms: u64,

    /// 西交 NetID / 学号（也可用配置文件或环境变量 CHARON_USERNAME）
    #[arg(long, global = true)]
    username: Option<String>,

    /// 西交统一身份密码（也可用配置文件或环境变量 CHARON_PASSWORD）
    #[arg(long, global = true)]
    password: Option<String>,

    /// 可选：交大 WebVPN 会话 Cookie（也可用环境变量 CHARON_WEBVPN_COOKIE）
    #[arg(long, global = true)]
    cookie: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 启动纯服务无 UI 守护进程：Layer 1 私有 DNS (UDP) + Layer 2 按 Host 透明摆渡路由 (HTTP)
    Daemon {
        /// 本地私有 DNS UDP 端口（若被占用且启用 --manage-channel 时自动回退空闲端口）
        #[arg(long, default_value_t = DEFAULT_DNS_PORT)]
        dns_port: u16,
        /// 本地 Host 摆渡 HTTP 监听地址（默认 127.0.0.1:8080；启用 --manage-channel 时可传 127.0.0.1:0）
        #[arg(short, long, default_value_t = format!("127.0.0.1:{DEFAULT_HTTP_PORT}"))]
        listen: String,
        /// 自动托管系统校园通道（Split DNS + 本地证书信任 + 80/443 端口桥，退出时自动清理；需 root/管理员权限）
        #[arg(long)]
        manage_channel: bool,
        /// 明确允许为私有域名添加系统代理绕过项（macOS、Windows）。默认不改。
        #[arg(long, requires = "manage_channel")]
        manage_bypass: bool,
    },
    /// 生成默认配置文件 charon.toml（Unix 自动 chmod 600）
    InitConfig {
        /// 输出路径（省略则写入默认配置路径）
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// 输出无 UI 系统服务模板（systemd unit 等）
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// 管理系统局部 Split DNS 配置（仅接管指定私有后缀，绝不碰全局 DNS）
    Dns {
        #[command(subcommand)]
        action: DnsAction,
    },
    /// 查询 Atlas 路由建议、可用实例及对应的 WebVPN 映射地址
    Route {
        /// 服务逻辑名，如 community-api / welcome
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
enum ServiceAction {
    /// 打印可直接部署在 Linux 服务器上的 systemd unit 模板
    PrintSystemd {
        /// charon 二进制路径
        #[arg(long, default_value = "/usr/local/bin/charon")]
        bin: String,
        /// 配置文件路径
        #[arg(long, default_value = "/etc/xjtu-olympus/charon.toml")]
        config_path: String,
    },
}

#[derive(Subcommand, Debug)]
enum DnsAction {
    /// 只读检查系统接入风险，不改配置、不提权、不发起网络请求
    Preflight,
    /// 查看当前系统 Split DNS 状态
    Status,
    /// 安装仅接管私有后缀的局部 Split DNS 规则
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

fn print_banner(
    zone: &str,
    dns_port: u16,
    listen: &str,
    atlas: &str,
    group: &str,
    ferry_portless: Option<Ipv4Addr>,
    https_ready: bool,
) {
    println!(
        "\x1b[35m{BANNER}\x1b[0m :: XJTU Olympus (Headless Service) ::  \x1b[36m(charon v{})\x1b[0m",
        env!("CARGO_PKG_VERSION")
    );
    println!("  Layer 1 Private DNS : udp://127.0.0.1:{dns_port}  (*.{zone})");
    if let Some(ip) = ferry_portless {
        if https_ready {
            println!("  Layer 2 Host Ferry  : https://{ip}:443 & http://{ip}:80  (https://welcome.{zone})");
        } else {
            println!("  Layer 2 Host Ferry  : http://{ip}:80 -> http://{listen}  (http://welcome.{zone})");
        }
    } else {
        println!("  Layer 2 Host Ferry  : http://{listen}  (e.g. http://welcome.{zone}:8080/)");
    }
    println!("  Atlas Control Plane : {atlas}  (group: {group})\n");
}

fn main() -> Result<()> {
    // 内部受控模式：供无 UI 通道或跨平台管理员脚本拉起的回环转发桥
    if platform::maybe_run_internal_port_bridge_from_args()? {
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main())
}

async fn async_main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "charon=info".into()),
        )
        .init();

    let cli = Cli::parse();

    let file_cfg = match &cli.config {
        Some(path) => UserConfig::load_from(path)
            .with_context(|| format!("读取配置文件失败: {}", path.display()))?,
        None => UserConfig::load_or_default(),
    };

    let atlas_url = cli
        .atlas
        .clone()
        .or_else(|| std::env::var("CHARON_ATLAS_URL").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if file_cfg.atlas_url.trim().is_empty() {
                DEFAULT_ATLAS_URL.to_string()
            } else {
                file_cfg.atlas_url.clone()
            }
        });
    let atlas_secret = cli
        .atlas_secret
        .clone()
        .or_else(|| std::env::var("CHARON_ATLAS_SECRET").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| file_cfg.atlas_secret.clone());
    let group = cli
        .group
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if file_cfg.group.trim().is_empty() {
                "prod".to_string()
            } else {
                file_cfg.group.clone()
            }
        });
    let zone = cli
        .zone
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if file_cfg.dns_zone.trim().is_empty() {
                DEFAULT_DNS_ZONE.to_string()
            } else {
                file_cfg.dns_zone.clone()
            }
        });
    if matches!(
        cli.command,
        Command::Dns {
            action: DnsAction::Preflight
        }
    ) {
        let report = charon::preflight::inspect(&zone)?;
        println!("检查域名 {zone} 及其子域名");
        for issue in &report.findings {
            println!("[{:?}] {}  {}", issue.severity, issue.code, issue.message);
        }
        println!("未验证 TUN、浏览器自定义 DNS、端口占用及端到端连通性。");
        report.ensure_allowed()?;
        println!("已检查项未发现阻断问题。系统代理绕过默认关闭。");
        return Ok(());
    }
    let username = cli
        .username
        .clone()
        .or_else(|| std::env::var("CHARON_USERNAME").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| file_cfg.username.clone());
    let password = cli
        .password
        .clone()
        .or_else(|| std::env::var("CHARON_PASSWORD").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| file_cfg.password.clone());

    let mut cfg = CharonConfig::default()
        .with_atlas_url(&atlas_url)
        .with_atlas_secret(&atlas_secret)
        .with_group(&group)
        .with_dns_zone(&zone);
    cfg.webvpn_origin = cli.webvpn.trim().trim_end_matches('/').to_string();
    cfg.direct_timeout = Duration::from_millis(cli.direct_timeout_ms);

    let client = CharonClient::new(cfg.clone())?;
    let cookie = cli
        .cookie
        .clone()
        .or_else(|| std::env::var("CHARON_WEBVPN_COOKIE").ok());
    if cookie.is_some() {
        client.set_webvpn_cookie(cookie.clone()).await;
    }

    match cli.command {
        Command::InitConfig { output } => {
            let path = output.unwrap_or_else(user_config::config_file_path);
            let sample = UserConfig::default();
            sample
                .save_to(&path)
                .with_context(|| format!("写入配置模板失败: {}", path.display()))?;
            println!("已生成默认配置文件：{}", path.display());
            println!("请填入 username / password 后运行：charon daemon --manage-channel");
        }
        Command::Service { action } => match action {
            ServiceAction::PrintSystemd { bin, config_path } => {
                println!(
                    r#"[Unit]
Description=XJTU-Olympus Charon Headless Campus Ferry & Private Split DNS
After=network-online.target systemd-resolved.service
Wants=network-online.target

[Service]
Type=simple
ExecStart={bin} --config {config_path} daemon --listen 127.0.0.1:0 --manage-channel
ExecStopPost=-{bin} --config {config_path} dns cleanup
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target"#
                );
            }
        },
        Command::Dns { action } => match action {
            DnsAction::Preflight => unreachable!("preflight runs before client initialization"),
            DnsAction::Status => {
                if let Some(record) = platform::state::load_state() {
                    println!(
                        "record:     {} {:?} (pid {})",
                        record.zone, record.phase, record.owner_pid
                    );
                }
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
                println!("已完成本地接入记录清理检查：*.{}", cfg.dns.zone);
            }
        },
        Command::Daemon {
            dns_port,
            listen,
            manage_channel,
            manage_bypass,
        } => {
            if dns_port != 0
                && let Some(record) = platform::state::load_state()
                && record.listen_port == dns_port
                && record.zone != cfg.dns.zone
            {
                anyhow::bail!("该 DNS 端口已有其他域名的接入记录，请使用 --dns-port 0 分配临时端口");
            }
            if manage_channel {
                // 先报告阻断项，再进行学校登录、创建证书或启动本地任务。
                charon::preflight::inspect(&cfg.dns.zone)?.ensure_allowed()?;
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                anyhow::ensure!(!manage_bypass, "当前平台不支持系统代理绕过设置");
            }
            // 若配置了西交账号密码且未显式传入 Cookie，自动完成 WebVPN 登录并启动会话保活
            if cookie.is_none() && !username.trim().is_empty() && !password.is_empty() {
                match client.login_webvpn(&username, &password).await {
                    Ok(user) => info!(user = %user, "无 UI 服务已自动登录西交 WebVPN"),
                    Err(err) => warn!(error = %err, "启动时自动登录 WebVPN 未成功（校内直连不受影响）"),
                }
            }

            let listener = TcpListener::bind(&listen)
                .await
                .with_context(|| format!("监听地址绑定失败: {listen}"))?;
            let actual_http_addr = listener.local_addr()?;

            let dns_socket = match UdpSocket::bind((cfg.dns.listen_ip, dns_port)).await {
                Ok(s) => s,
                Err(_) if manage_channel => UdpSocket::bind((cfg.dns.listen_ip, 0))
                    .await
                    .context("分配空闲 DNS UDP 端口失败")?,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("绑定私有 DNS 地址 {}:{} 失败", cfg.dns.listen_ip, dns_port)
                    });
                }
            };
            let actual_dns_port = dns_socket.local_addr()?.port();

            let registry =
                DynamicDnsRegistry::new(&cfg.dns.zone, cfg.dns.ferry_ip, cfg.dns.stale_grace);
            let syncer = AtlasSyncer::new(client.clone(), registry.clone(), cfg.dns.sync_interval);
            syncer.sync_once(true).await;

            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
            tokio::spawn(syncer.run_until_shutdown(shutdown_rx.clone()));

            // 后台 WebVPN 会话保活（每 15 分钟校验一次，过期自动重登）
            if cookie.is_none() && !username.trim().is_empty() && !password.is_empty() {
                let keep_client = client.clone();
                let u = username.clone();
                let p = password.clone();
                let mut rx_keep = shutdown_rx.clone();
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_secs(900));
                    tick.tick().await;
                    loop {
                        tokio::select! {
                            _ = rx_keep.changed() => {
                                if *rx_keep.borrow() { break; }
                            }
                            _ = tick.tick() => {
                                if keep_client.verify_webvpn().await.is_err() {
                                    match keep_client.login_webvpn(&u, &p).await {
                                        Ok(who) => info!(user = %who, "WebVPN 会话已自动续期"),
                                        Err(err) => warn!(error = %err, "WebVPN 自动续期失败"),
                                    }
                                }
                            }
                        }
                    }
                });
            }

            let dns_server = PrivateDnsServer::new(
                SocketAddr::from((cfg.dns.listen_ip, actual_dns_port)),
                cfg.dns.record_ttl_secs,
                registry.clone(),
                client.clone(),
            );
            let rx_dns = shutdown_rx.clone();
            tokio::spawn(async move {
                if let Err(err) = dns_server.run_with_socket(dns_socket, rx_dns).await {
                    tracing::error!(error = %err, "私有 DNS 服务异常退出");
                }
            });

            let app = build_ferry_router(client, registry.clone());

            let mut portless_ip = None;
            let mut https_ready = false;
            if manage_channel {
                let exe = std::env::current_exe().context("无法获取 charon 可执行文件路径")?;
                let ferry_ip = platform::pick_available_ferry_ip();

                let tls_setup = match tls::ensure_local_tls_material(&cfg.dns.zone).and_then(
                    |mat| {
                        Ok((
                            mat.ca_cert_path.clone(),
                            tls::build_rustls_server_config(&mat)?,
                        ))
                    },
                ) {
                    Ok((ca_path, srv_cfg)) => match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
                        Ok(hl) => {
                            let hp = hl.local_addr().map(|a| a.port()).unwrap_or(0);
                            let app_https = app.clone();
                            let rx_https = shutdown_rx.clone();
                            tokio::spawn(async move {
                                tls::serve_https_ferry(hl, app_https, srv_cfg, rx_https).await;
                            });
                            Some((hp, ca_path))
                        }
                        Err(err) => {
                            warn!(error = %err, "绑定内部 HTTPS 端口失败，仅启用 HTTP");
                            None
                        }
                    },
                    Err(err) => {
                        warn!(error = %err, "生成本地 HTTPS 证书失败，仅启用 HTTP");
                        None
                    }
                };

                let https_port = tls_setup.as_ref().map(|(p, _)| *p);
                let ca_cert_path = tls_setup.as_ref().map(|(_, p)| p.as_path());
                platform::enable_campus_channel_with_options(
                    &cfg.dns.zone,
                    Ipv4Addr::LOCALHOST,
                    actual_dns_port,
                    ferry_ip,
                    actual_http_addr.port(),
                    https_port,
                    ca_cert_path,
                    &exe,
                    platform::ChannelOptions {
                        allow_gui_prompt: false,
                        manage_bypass,
                    },
                )?;
                let mut ready = false;
                for _ in 0..8 {
                    if !ready
                        && tokio::time::timeout(
                            Duration::from_millis(120),
                            TcpStream::connect((ferry_ip, 80)),
                        )
                        .await
                        .is_ok_and(|r| r.is_ok())
                    {
                        ready = true;
                    }
                    if https_port.is_some()
                        && !https_ready
                        && tokio::time::timeout(
                            Duration::from_millis(120),
                            TcpStream::connect((ferry_ip, 443)),
                        )
                        .await
                        .is_ok_and(|r| r.is_ok())
                    {
                        https_ready = true;
                    }
                    if ready && (https_port.is_none() || https_ready) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                if ready || https_ready {
                    registry.set_ferry_mode(ferry_ip, true).await;
                    portless_ip = Some(ferry_ip);
                } else {
                    registry.set_ferry_mode(Ipv4Addr::LOCALHOST, false).await;
                    warn!(
                        ferry_ip = %ferry_ip,
                        http_port = actual_http_addr.port(),
                        "80/443 端口桥接未就绪，自动降级为带端口访问"
                    );
                }
            }

            print_banner(
                &cfg.dns.zone,
                actual_dns_port,
                &actual_http_addr.to_string(),
                &atlas_url,
                &group,
                portless_ip,
                https_ready,
            );
            info!(
                listen = %actual_http_addr,
                dns_port = actual_dns_port,
                zone = %cfg.dns.zone,
                manage_channel,
                "charon 纯服务模式已启动"
            );

            let zone_cleanup = cfg.dns.zone.clone();
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    wait_shutdown_signal().await;
                    let _ = shutdown_tx.send(true);
                })
                .await
                .context("charon 本地代理异常退出")?;

            if manage_channel {
                platform::stop_port_bridge_silently();
                if let Err(err) = platform::cleanup_split_dns(&zone_cleanup, false) {
                    warn!(error = %err, "退出时清理校园通道提示");
                } else {
                    info!("退出时已自动还原系统 Split DNS 与代理配置");
                }
            }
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

async fn wait_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
