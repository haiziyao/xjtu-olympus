use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use charon::{
    AtlasSyncer, CaptchaChallenge, CharonClient, CharonConfig, DEFAULT_DNS_PORT, DEFAULT_HTTP_PORT,
    DynamicDnsRegistry, FERRY_LOOPBACK_IP, LoginOutcome, PrivateDnsServer, UserConfig,
    build_ferry_router, platform,
};
use proto::RequestAdvice;
use slint::ComponentHandle;
use tokio::net::TcpListener;
use tokio::sync::watch;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 内部受控模式：供 macOS 管理员授权拉起的轻量级回环 80 端口转发桥（不初始化 GUI 窗口）
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--internal-port-bridge") {
        if args.len() != 6 {
            eprintln!("usage: charon-gui --internal-port-bridge <listen> <target> <owner_pid> <token_path>");
            std::process::exit(2);
        }
        let listen: SocketAddr = args[2].parse()?;
        let target: SocketAddr = args[3].parse()?;
        let owner_pid: u32 = args[4].parse()?;
        let token_path = PathBuf::from(&args[5]);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(platform::run_internal_port_bridge(
            listen, target, owner_pid, token_path,
        ))?;
        return Ok(());
    }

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

    let saved = UserConfig::load_or_default();
    let mut cfg = CharonConfig::default()
        .with_atlas_url(&saved.atlas_url)
        .with_group(&saved.group)
        .with_dns_zone(&saved.dns_zone);
    cfg.dns.ferry_ip = FERRY_LOOPBACK_IP;

    let zone = cfg.dns.zone.clone();
    let client = CharonClient::new(cfg.clone())?;
    let registry = DynamicDnsRegistry::new(&cfg.dns.zone, FERRY_LOOPBACK_IP, cfg.dns.stale_grace);

    let channel_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let pending_captcha: Arc<Mutex<Option<CaptchaChallenge>>> = Arc::new(Mutex::new(None));

    let ui = CharonWindow::new()?;
    ui.set_username(saved.username.clone().into());
    ui.set_password(saved.password.clone().into());
    ui.set_atlas_url(saved.atlas_url.clone().into());
    ui.set_autostart_enabled(platform::autostart_enabled());

    // 后台立即拉取一次 Atlas 目录以刷新顶部状态胶囊
    spawn_status_sync(&rt_handle, ui.as_weak(), client.clone(), registry.clone());

    // 1. 任意输入框变动即自动落盘到 ~/.config/xjtu-olympus/charon.toml (0600)
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let registry = registry.clone();
        let rt = rt_handle.clone();
        let group = cfg.group.clone();
        let zone = zone.clone();
        ui.on_config_changed(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let atlas_url = ui.get_atlas_url().to_string();
            let user_cfg = UserConfig {
                username: ui.get_username().to_string(),
                password: ui.get_password().to_string(),
                atlas_url: atlas_url.clone(),
                group: group.clone(),
                dns_zone: zone.clone(),
                autostart: ui.get_autostart_enabled(),
            };
            if let Err(err) = user_cfg.save() {
                ui.set_footer_error(true);
                ui.set_footer_text(format!("保存配置失败: {err}").into());
            }

            let trimmed = atlas_url.trim().to_string();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                let client = client.clone();
                let registry = registry.clone();
                let ui_weak = ui.as_weak();
                rt.spawn(async move {
                    let prev = client.atlas_url().await;
                    let next = trimmed.trim_end_matches('/').to_string();
                    if prev != next {
                        client.set_atlas_url(&next).await;
                        sync_once_and_update_pill(ui_weak, client, registry).await;
                    }
                });
            }
        });
    }

    // 2. 西交 CAS -> WebVPN 登录（自动保存凭据 + 支持图形验证码二次提交）
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let rt = rt_handle.clone();
        let pending_captcha = pending_captcha.clone();
        let group = cfg.group.clone();
        let zone = zone.clone();
        ui.on_submit_login(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let username = ui.get_username().to_string();
            let password = ui.get_password().to_string();
            let captcha_code = ui.get_captcha_code().to_string();

            let user_cfg = UserConfig {
                username: username.clone(),
                password: password.clone(),
                atlas_url: ui.get_atlas_url().to_string(),
                group: group.clone(),
                dns_zone: zone.clone(),
                autostart: ui.get_autostart_enabled(),
            };
            let _ = user_cfg.save();

            ui.set_busy(true);
            ui.set_footer_error(false);
            ui.set_footer_text("正在连接交大统一身份认证...".into());

            let challenge = pending_captcha.lock().unwrap().clone();
            let ui_weak = ui.as_weak();
            let client = client.clone();
            let pending_captcha = pending_captcha.clone();

            rt.spawn(async move {
                let res = client
                    .login_webvpn_interactive(
                        &username,
                        &password,
                        challenge.as_ref(),
                        &captcha_code,
                    )
                    .await;

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    ui.set_busy(false);
                    match res {
                        Ok(LoginOutcome::Success { username }) => {
                            *pending_captcha.lock().unwrap() = None;
                            ui.set_logged_in(true);
                            ui.set_logged_in_user(username.clone().into());
                            ui.set_captcha_visible(false);
                            ui.set_captcha_code("".into());
                            ui.set_footer_error(false);
                            ui.set_footer_text(
                                format!("登录成功（{username}），可开启「校园通道」").into(),
                            );
                        }
                        Ok(LoginOutcome::CaptchaRequired(ch)) => {
                            let img = load_slint_image_from_bytes(&ch.image_bytes);
                            let msg = ch.message.clone();
                            *pending_captcha.lock().unwrap() = Some(ch);
                            if let Some(img) = img {
                                ui.set_captcha_image(img);
                            }
                            ui.set_captcha_visible(true);
                            ui.set_captcha_code("".into());
                            ui.set_footer_error(true);
                            ui.set_footer_text(msg.into());
                        }
                        Err(err) => {
                            *pending_captcha.lock().unwrap() = None;
                            ui.set_captcha_visible(false);
                            ui.set_footer_error(true);
                            ui.set_footer_text(format!("{err}").into());
                        }
                    }
                });
            });
        });
    }

    // 3. 点击刷新图形验证码
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let rt = rt_handle.clone();
        let pending_captcha = pending_captcha.clone();
        ui.on_refresh_captcha(move || {
            let Some(ch) = pending_captcha.lock().unwrap().clone() else {
                return;
            };
            let ui_weak = ui_weak.clone();
            let client = client.clone();
            rt.spawn(async move {
                if let Ok(bytes) = client.refresh_captcha_image(&ch).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade()
                            && let Some(img) = load_slint_image_from_bytes(&bytes)
                        {
                            ui.set_captcha_image(img);
                        }
                    });
                }
            });
        });
    }

    // 4. 开机自启动开关（macOS LaunchAgent）
    {
        let ui_weak = ui.as_weak();
        let group = cfg.group.clone();
        let zone = zone.clone();
        ui.on_toggle_autostart(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let next = !ui.get_autostart_enabled();
            let Ok(exe) = std::env::current_exe() else {
                ui.set_footer_error(true);
                ui.set_footer_text("无法定位当前程序路径".into());
                return;
            };
            match platform::set_autostart(next, &exe) {
                Ok(()) => {
                    ui.set_autostart_enabled(next);
                    let user_cfg = UserConfig {
                        username: ui.get_username().to_string(),
                        password: ui.get_password().to_string(),
                        atlas_url: ui.get_atlas_url().to_string(),
                        group: group.clone(),
                        dns_zone: zone.clone(),
                        autostart: next,
                    };
                    let _ = user_cfg.save();
                    ui.set_footer_error(false);
                    ui.set_footer_text(
                        if next {
                            "已开启开机自启动"
                        } else {
                            "已关闭开机自启动"
                        }
                        .into(),
                    );
                }
                Err(err) => {
                    ui.set_footer_error(true);
                    ui.set_footer_text(format!("{err}").into());
                }
            }
        });
    }

    // 5. 「校园通道」总开关：一键启停 Layer 1 DNS + Layer 2 转发 + Split DNS + 系统代理绕过 + 免端口 80 桥
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let registry = registry.clone();
        let cfg = cfg.clone();
        let rt = rt_handle.clone();
        let channel_shutdown = channel_shutdown.clone();
        ui.on_toggle_channel(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_channel_enabled() {
                ui.set_busy(true);
                if let Some(tx) = channel_shutdown.lock().unwrap().take() {
                    let _ = tx.send(true);
                }
                platform::stop_port_bridge_silently();
                let res = platform::cleanup_split_dns(&cfg.dns.zone, true);
                ui.set_busy(false);
                ui.set_channel_enabled(false);
                match res {
                    Ok(()) => {
                        ui.set_footer_error(false);
                        ui.set_footer_text("校园通道已关闭，系统网络与代理配置已还原".into());
                    }
                    Err(err) => {
                        ui.set_footer_error(true);
                        ui.set_footer_text(format!("本地服务已停，系统清理提示：{err}").into());
                    }
                }
                spawn_status_sync(&rt, ui.as_weak(), client.clone(), registry.clone());
                return;
            }

            let Ok(exe_path) = std::env::current_exe() else {
                ui.set_footer_error(true);
                ui.set_footer_text("无法定位 Charon 可执行文件路径".into());
                return;
            };

            ui.set_busy(true);
            ui.set_footer_error(false);
            ui.set_footer_text("正在开启校园通道（需管理员授权以配置局部 DNS 与免端口转发）...".into());

            let ui_weak = ui.as_weak();
            let client = client.clone();
            let registry = registry.clone();
            let cfg = cfg.clone();
            let channel_shutdown = channel_shutdown.clone();

            rt.spawn(async move {
                let listen_addr = format!("127.0.0.1:{DEFAULT_HTTP_PORT}");
                let listener = match TcpListener::bind(&listen_addr).await {
                    Ok(l) => l,
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_busy(false);
                                ui.set_footer_error(true);
                                ui.set_footer_text(format!("本地端口 {listen_addr} 已被占用: {err}").into());
                            }
                        });
                        return;
                    }
                };

                // 先启用系统层：Split DNS + 系统代理绕过 + 127.0.254.1:80 转发桥
                let zone_clone = cfg.dns.zone.clone();
                let install_res = tokio::task::spawn_blocking(move || {
                    platform::enable_campus_channel(
                        &zone_clone,
                        Ipv4Addr::LOCALHOST,
                        DEFAULT_DNS_PORT,
                        DEFAULT_HTTP_PORT,
                        &exe_path,
                        true,
                    )
                })
                .await
                .unwrap_or_else(|e| Err(charon::CharonError::PlatformDns(e.to_string())));

                if let Err(err) = install_res {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_busy(false);
                            ui.set_channel_enabled(false);
                            ui.set_footer_error(true);
                            ui.set_footer_text(format!("{err}").into());
                        }
                    });
                    return;
                }

                // 启用免端口模式（DNS 返回专用回环 127.0.254.1，非 80 端口 HTTP 服务校内外均免端口直达）
                registry.set_ferry_mode(FERRY_LOOPBACK_IP, true).await;

                let (tx, rx) = watch::channel(false);
                *channel_shutdown.lock().unwrap() = Some(tx);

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

                let pill = format_status_pill(&registry, true).await;
                let _ = slint::invoke_from_event_loop({
                    let ui_weak = ui_weak.clone();
                    let zone = cfg.dns.zone.clone();
                    move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_busy(false);
                            ui.set_channel_enabled(true);
                            ui.set_status_pill(pill.into());
                            ui.set_footer_error(false);
                            ui.set_footer_text(
                                format!(
                                    "已就绪：浏览器直接访问 http://welcome.{zone}（免端口）"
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
            });
        });
    }

    // 6. 点击顶部快捷入口打开浏览器
    {
        let zone = zone.clone();
        ui.on_open_portal(move || {
            let url = format!("http://welcome.{zone}");
            #[cfg(target_os = "macos")]
            let _ = Command::new("open").arg(&url).spawn();
            #[cfg(target_os = "linux")]
            let _ = Command::new("xdg-open").arg(&url).spawn();
        });
    }

    ui.run()?;

    // 窗口退出时优雅停止后台两层服务并让免端口 80 桥自动退出
    if let Some(tx) = channel_shutdown.lock().unwrap().take() {
        let _ = tx.send(true);
    }
    platform::stop_port_bridge_silently();
    Ok(())
}

fn spawn_status_sync(
    rt: &tokio::runtime::Handle,
    ui_weak: slint::Weak<CharonWindow>,
    client: CharonClient,
    registry: DynamicDnsRegistry,
) {
    rt.spawn(async move {
        sync_once_and_update_pill(ui_weak, client, registry).await;
    });
}

async fn sync_once_and_update_pill(
    ui_weak: slint::Weak<CharonWindow>,
    client: CharonClient,
    registry: DynamicDnsRegistry,
) {
    let syncer = AtlasSyncer::new(client, registry.clone(), std::time::Duration::from_secs(15));
    let _ = syncer.sync_once(true).await;
    let pill_on = format_status_pill(&registry, true).await;
    let pill_off = format_status_pill(&registry, false).await;
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui_weak.upgrade() {
            let text = if ui.get_channel_enabled() {
                pill_on
            } else {
                pill_off
            };
            ui.set_status_pill(text.into());
        }
    });
}

async fn format_status_pill(registry: &DynamicDnsRegistry, channel_enabled: bool) -> String {
    match registry.snapshot().await {
        Some(snap) => {
            let n = snap.nodes.len();
            let mode = match snap.request_advice {
                RequestAdvice::Direct => "校内直连",
                RequestAdvice::Proxy => "校外 WebVPN",
            };
            if channel_enabled {
                format!("● {mode} · {n} 节点在线")
            } else {
                format!("未开启 · {mode} · {n} 节点")
            }
        }
        None => {
            if channel_enabled {
                "● 校园通道运行中 · Atlas 同步中".to_string()
            } else {
                "未开启 · 等待 Atlas 同步".to_string()
            }
        }
    }
}

fn load_slint_image_from_bytes(bytes: &[u8]) -> Option<slint::Image> {
    let ext = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else if bytes.starts_with(b"GIF") {
        "gif"
    } else {
        "png"
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("charon-captcha-{nonce}.{ext}"));
    std::fs::write(&tmp, bytes).ok()?;
    let img = slint::Image::load_from_path(&tmp).ok();
    let _ = std::fs::remove_file(&tmp);
    img
}
