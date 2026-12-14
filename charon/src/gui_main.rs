use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use charon::{
    AtlasSyncer, CharonClient, CharonConfig, CharonRequest, DEFAULT_DNS_PORT, DEFAULT_HTTP_PORT,
    DynamicDnsRegistry, PrivateDnsServer, build_ferry_router, platform,
};
use slint::ComponentHandle;
use tokio::net::TcpListener;
use tokio::sync::watch;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "charon=info".into()),
        )
        .init();

    // 独立单线程 Tokio 后台运行时，避免阻塞 Slint 主 UI 线程
    let runtime = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let rt_handle = runtime.handle().clone();
    std::thread::spawn(move || {
        runtime.block_on(std::future::pending::<()>());
    });

    let cfg = CharonConfig::default().with_group("prod");
    let zone = cfg.dns.zone.clone();
    let client = CharonClient::new(cfg.clone())?;
    let registry = DynamicDnsRegistry::new(&cfg.dns.zone, cfg.dns.ferry_ip, cfg.dns.stale_grace);

    let ferry_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));

    let ui = CharonWindow::new()?;
    ui.set_dns_zone(zone.clone().into());
    ui.set_ferry_addr(format!("127.0.0.1:{DEFAULT_HTTP_PORT}").into());

    if let Ok(st) = platform::split_dns_status(&zone) {
        ui.set_split_dns_installed(st.installed && st.managed_by_charon);
    }

    // 启动时后台先同步一次 Atlas 目录并在界面展示在线节点摘要
    {
        let ui_weak = ui.as_weak();
        let syncer = AtlasSyncer::new(client.clone(), registry.clone(), cfg.dns.sync_interval);
        let reg = registry.clone();
        rt_handle.spawn(async move {
            let ok = syncer.sync_once(true).await;
            let summary = if let Some(snap) = reg.snapshot().await {
                let names: Vec<String> = snap
                    .nodes
                    .iter()
                    .map(|n| format!("{} ({})", n.node_id, n.campus_ip))
                    .collect();
                format!(
                    "Atlas 已同步 · {:?} · 在线节点：{}",
                    snap.request_advice,
                    if names.is_empty() {
                        "无".to_string()
                    } else {
                        names.join(", ")
                    }
                )
            } else if ok {
                "Atlas 已连接，当前分组暂无节点".to_string()
            } else {
                "连接 Atlas 目录接口失败（请确认 Atlas 已升级支持 /api/v1/catalog）".to_string()
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_synced_summary(summary.into());
                }
            });
        });
    }

    // 1. 西交 CAS -> WebVPN 登录
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let rt = rt_handle.clone();
        ui.on_submit_login(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let username = ui.get_username().to_string();
            let password = ui.get_password().to_string();
            ui.set_busy(true);
            ui.set_status_error(false);
            ui.set_status_text("正在向交大 CAS 请求公钥并完成 WebVPN 登录...".into());

            let ui_weak = ui.as_weak();
            let client = client.clone();
            rt.spawn(async move {
                let res = client.login_webvpn(&username, &password).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_busy(false);
                        match res {
                            Ok(user) => {
                                ui.set_logged_in(true);
                                ui.set_logged_in_user(user.clone().into());
                                ui.set_password("".into());
                                ui.set_status_error(false);
                                ui.set_status_text(
                                    format!("登录成功（{user}），WebVPN 会话已就绪！").into(),
                                );
                            }
                            Err(err) => {
                                ui.set_status_error(true);
                                ui.set_status_text(format!("{err}").into());
                            }
                        }
                    }
                });
            });
        });
    }

    // 2. 开启 / 关闭并清理系统 Split DNS（仅接管 *.hub.xjtu.cn，绝不碰全局 DNS）
    {
        let ui_weak = ui.as_weak();
        let zone = zone.clone();
        ui.on_toggle_split_dns(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_split_dns_installed() {
                match platform::cleanup_split_dns(&zone, true) {
                    Ok(()) => {
                        ui.set_split_dns_installed(false);
                        ui.set_status_error(false);
                        ui.set_status_text(
                            format!("已清理系统 Split DNS（*.{zone}），系统网络已完全还原").into(),
                        );
                    }
                    Err(err) => {
                        ui.set_status_error(true);
                        ui.set_status_text(format!("{err}").into());
                    }
                }
            } else {
                match platform::install_split_dns(&zone, Ipv4Addr::LOCALHOST, DEFAULT_DNS_PORT, true)
                {
                    Ok(()) => {
                        ui.set_split_dns_installed(true);
                        ui.set_status_error(false);
                        ui.set_status_text(
                            format!(
                                "已开启局部 Split DNS：*.{zone} -> 127.0.0.1:{DEFAULT_DNS_PORT}（普通互联网零接管）"
                            )
                            .into(),
                        );
                    }
                    Err(err) => {
                        ui.set_status_error(true);
                        ui.set_status_text(format!("{err}").into());
                    }
                }
            }
        });
    }

    // 3. 启动 / 停止两层服务（Layer 1 私有 DNS :15353 + Layer 2 Host 路由转发 :8080）
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let registry = registry.clone();
        let cfg = cfg.clone();
        let rt = rt_handle.clone();
        let ferry_shutdown = ferry_shutdown.clone();
        ui.on_toggle_ferry(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_ferry_running() {
                if let Some(tx) = ferry_shutdown.lock().unwrap().take() {
                    let _ = tx.send(true);
                }
                ui.set_ferry_running(false);
                ui.set_status_error(false);
                ui.set_status_text("两层服务（私有 DNS + 本地摆渡）已停止".into());
                return;
            }

            let listen = ui.get_ferry_addr().to_string();
            let ui_weak = ui.as_weak();
            let client = client.clone();
            let registry = registry.clone();
            let cfg = cfg.clone();
            let ferry_shutdown = ferry_shutdown.clone();
            rt.spawn(async move {
                match TcpListener::bind(&listen).await {
                    Ok(listener) => {
                        let (tx, rx) = watch::channel(false);
                        *ferry_shutdown.lock().unwrap() = Some(tx);

                        let syncer = AtlasSyncer::new(
                            client.clone(),
                            registry.clone(),
                            cfg.dns.sync_interval,
                        );
                        syncer.sync_once(true).await;
                        tokio::spawn(syncer.run_until_shutdown(rx.clone()));

                        let dns_server = PrivateDnsServer::new(
                            SocketAddr::from((cfg.dns.listen_ip, DEFAULT_DNS_PORT)),
                            cfg.dns.record_ttl_secs,
                            registry.clone(),
                            client.clone(),
                        );
                        let mut rx_http = rx.clone();
                        tokio::spawn(async move {
                            let _ = dns_server.run_until_shutdown(rx).await;
                        });

                        let _ = slint::invoke_from_event_loop({
                            let ui_weak = ui_weak.clone();
                            let listen = listen.clone();
                            let zone = cfg.dns.zone.clone();
                            move || {
                                if let Some(ui) = ui_weak.upgrade() {
                                    ui.set_ferry_running(true);
                                    ui.set_status_error(false);
                                    ui.set_status_text(
                                        format!(
                                            "两层服务已运行：DNS :{DEFAULT_DNS_PORT} + Host 转发 {listen}，可访问 http://orangepi-1.{zone}:8080/health"
                                        )
                                        .into(),
                                    );
                                }
                            }
                        });

                        let app = build_ferry_router(client, registry);
                        let _ = axum::serve(listener, app)
                            .with_graceful_shutdown(async move {
                                while rx_http.changed().await.is_ok() {
                                    if *rx_http.borrow() {
                                        break;
                                    }
                                }
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_ferry_running(false);
                                ui.set_status_error(true);
                                ui.set_status_text(format!("启动两层服务失败：{err}").into());
                            }
                        });
                    }
                }
            });
        });
    }

    // 4. 一键实测访问香橙派 (/health)
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let rt = rt_handle.clone();
        ui.on_test_campus(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let service = ui.get_service_name().to_string();
            ui.set_busy(true);
            ui.set_probe_result("正在查询 Atlas 路由并请求香橙派...".into());

            let ui_weak = ui.as_weak();
            let client = client.clone();
            rt.spawn(async move {
                let started = Instant::now();
                let res = client
                    .request_auto(&service, CharonRequest::get("/health"))
                    .await;
                let elapsed_ms = started.elapsed().as_millis();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_busy(false);
                        match res {
                            Ok(resp) => {
                                let node = resp.node_id.as_deref().unwrap_or("-");
                                let preview: String =
                                    resp.text_lossy().trim().chars().take(48).collect();
                                ui.set_status_error(false);
                                ui.set_probe_result(
                                    format!(
                                        "{} · {} · HTTP {} · {}ms · {}",
                                        resp.channel, node, resp.status, elapsed_ms, preview
                                    )
                                    .into(),
                                );
                            }
                            Err(err) => {
                                ui.set_status_error(true);
                                ui.set_probe_result(format!("失败：{err}").into());
                            }
                        }
                    }
                });
            });
        });
    }

    ui.run()?;

    // 窗口正常退出时停止后台两层服务
    if let Some(tx) = ferry_shutdown.lock().unwrap().take() {
        let _ = tx.send(true);
    }
    Ok(())
}
