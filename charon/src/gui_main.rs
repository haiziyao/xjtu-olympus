#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::net::{Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use charon::{
    AtlasSyncer, CaptchaChallenge, CharonClient, CharonConfig, DEFAULT_DNS_PORT,
    DynamicDnsRegistry, FERRY_LOOPBACK_IP, LoginOutcome, PrivateDnsServer, UserConfig,
    build_ferry_router, platform, tls,
};
use proto::RequestAdvice;
use slint::ComponentHandle;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 内部受控模式：供管理员授权拉起的轻量级回环转发桥（不初始化 GUI 窗口）
    if platform::maybe_run_internal_port_bridge_from_args()? {
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "charon=info".into()),
        )
        .init();

    let log_path = platform::state::init_log_file();
    platform::state::append_log(
        "INFO",
        &format!("Charon GUI 启动，日志文件：{}", log_path.display()),
    );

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
    let initial_secret = if saved.atlas_secret.trim().is_empty() {
        std::env::var("CHARON_ATLAS_SECRET").unwrap_or_default()
    } else {
        saved.atlas_secret.clone()
    };
    let mut cfg = CharonConfig::default()
        .with_atlas_url(&saved.atlas_url)
        .with_atlas_secret(&initial_secret)
        .with_group(&saved.group)
        .with_dns_zone(&saved.dns_zone);
    cfg.dns.ferry_ip = FERRY_LOOPBACK_IP;

    let zone = cfg.dns.zone.clone();
    let client = CharonClient::new(cfg.clone())?;
    let registry = DynamicDnsRegistry::new(&cfg.dns.zone, FERRY_LOOPBACK_IP, cfg.dns.stale_grace);

    let channel_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let pending_captcha: Arc<Mutex<Option<CaptchaChallenge>>> = Arc::new(Mutex::new(None));
    let active_portal_url: Arc<Mutex<String>> =
        Arc::new(Mutex::new(format!("https://welcome.{zone}")));

    let ui = CharonWindow::new()?;
    ui.set_username(saved.username.clone().into());
    ui.set_password(saved.password.clone().into());
    ui.set_atlas_url(saved.atlas_url.clone().into());
    ui.set_atlas_secret(initial_secret.into());
    ui.set_autostart_enabled(platform::autostart_enabled());

    // 后台立即拉取一次 Atlas 节点快照以刷新顶部状态胶囊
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
            let atlas_secret = ui.get_atlas_secret().to_string();
            let user_cfg = UserConfig {
                username: ui.get_username().to_string(),
                password: ui.get_password().to_string(),
                atlas_url: atlas_url.clone(),
                atlas_secret: atlas_secret.clone(),
                group: group.clone(),
                dns_zone: zone.clone(),
                autostart: ui.get_autostart_enabled(),
            };
            if let Err(err) = user_cfg.save() {
                platform::state::append_log("ERROR", &format!("保存 charon.toml 失败: {err}"));
                ui.set_footer_error(true);
                ui.set_footer_text("保存配置失败，请查看日志".into());
            }

            let trimmed = atlas_url.trim().to_string();
            let trimmed_secret = atlas_secret.trim().to_string();
            let client = client.clone();
            let registry = registry.clone();
            let ui_weak = ui.as_weak();
            rt.spawn(async move {
                let mut need_sync = false;
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    let prev = client.atlas_url().await;
                    let next = trimmed.trim_end_matches('/').to_string();
                    if prev != next {
                        platform::state::append_log("INFO", &format!("切换 Atlas 地址 -> {next}"));
                        client.set_atlas_url(&next).await;
                        need_sync = true;
                    }
                }
                if client.atlas_secret().await != trimmed_secret {
                    platform::state::append_log("INFO", "已更新 Atlas 识别头密钥");
                    client.set_atlas_secret(&trimmed_secret).await;
                    need_sync = true;
                }
                if need_sync {
                    sync_once_and_update_pill(ui_weak, client, registry).await;
                }
            });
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
                atlas_secret: ui.get_atlas_secret().to_string(),
                group: group.clone(),
                dns_zone: zone.clone(),
                autostart: ui.get_autostart_enabled(),
            };
            let _ = user_cfg.save();

            ui.set_busy(true);
            ui.set_footer_error(false);
            ui.set_footer_text("正在连接交大统一身份认证...".into());
            platform::state::append_log("INFO", &format!("发起 CAS -> WebVPN 登录: user={}", username.trim()));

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
                            platform::state::append_log("INFO", &format!("WebVPN 登录成功: {username}"));
                            *pending_captcha.lock().unwrap() = None;
                            ui.set_logged_in(true);
                            ui.set_logged_in_user(username.clone().into());
                            ui.set_captcha_visible(false);
                            ui.set_captcha_code("".into());
                            ui.set_footer_error(false);
                            ui.set_footer_text(format!("已登录 {username}，可开启校园通道").into());
                        }
                        Ok(LoginOutcome::CaptchaRequired(ch)) => {
                            platform::state::append_log("WARN", &format!("CAS 触发图形验证码: {}", ch.message));
                            let img = load_slint_image_from_bytes(&ch.image_bytes);
                            let msg = ch.message.clone();
                            *pending_captcha.lock().unwrap() = Some(ch);
                            if let Some(img) = img {
                                ui.set_captcha_image(img);
                            }
                            ui.set_captcha_visible(true);
                            ui.set_captcha_code("".into());
                            ui.set_footer_error(true);
                            ui.set_footer_text(summarize_line(&msg).into());
                        }
                        Err(err) => {
                            let raw = err.to_string();
                            platform::state::append_log("ERROR", &format!("登录失败: {raw}"));
                            *pending_captcha.lock().unwrap() = None;
                            ui.set_captcha_visible(false);
                            ui.set_footer_error(true);
                            ui.set_footer_text(summarize_line(&raw).into());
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
                    platform::state::append_log("INFO", &format!("开机自启动已设为 {next}"));
                    ui.set_autostart_enabled(next);
                    let user_cfg = UserConfig {
                        username: ui.get_username().to_string(),
                        password: ui.get_password().to_string(),
                        atlas_url: ui.get_atlas_url().to_string(),
                        atlas_secret: ui.get_atlas_secret().to_string(),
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
                    let raw = err.to_string();
                    platform::state::append_log("ERROR", &format!("设置开机自启动失败: {raw}"));
                    ui.set_footer_error(true);
                    ui.set_footer_text(summarize_line(&raw).into());
                }
            }
        });
    }

    // 5. 「校园通道」总开关：全自动防端口冲突探测 + Split DNS + 系统代理绕过 + 免端口 80 桥
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let registry = registry.clone();
        let cfg = cfg.clone();
        let rt = rt_handle.clone();
        let channel_shutdown = channel_shutdown.clone();
        let active_portal_url = active_portal_url.clone();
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
                        platform::state::append_log("INFO", "校园通道已关闭，系统网络配置已还原");
                        ui.set_footer_error(false);
                        ui.set_footer_text("校园通道已关闭，网络已还原".into());
                    }
                    Err(err) => {
                        let raw = err.to_string();
                        platform::state::append_log("WARN", &format!("关闭清理时提示: {raw}"));
                        ui.set_footer_error(true);
                        ui.set_footer_text(summarize_line(&raw).into());
                    }
                }
                spawn_status_sync(&rt, ui.as_weak(), client.clone(), registry.clone());
                return;
            }

            let Ok(exe_path) = std::env::current_exe() else {
                ui.set_footer_error(true);
                ui.set_footer_text("无法定位 Charon 可执行文件".into());
                return;
            };

            ui.set_busy(true);
            ui.set_footer_error(false);
            ui.set_footer_text("正在开启校园通道，请完成管理员授权...".into());

            let ui_weak = ui.as_weak();
            let client = client.clone();
            let registry = registry.clone();
            let cfg = cfg.clone();
            let channel_shutdown = channel_shutdown.clone();
            let active_portal_url = active_portal_url.clone();

            rt.spawn(async move {
                // Step A: 内部 HTTP / HTTPS 摆渡各绑定一个系统分配的绝对空闲端口 (127.0.0.1:0)，绝不与本地服务撞车
                let http_listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
                    Ok(l) => l,
                    Err(err) => {
                        let msg = format!("绑定内部 HTTP 空闲端口失败: {err}");
                        platform::state::append_log("ERROR", &msg);
                        set_ui_error(&ui_weak, "本地端口分配失败，请查看日志");
                        return;
                    }
                };
                let http_port = http_listener.local_addr().map(|a| a.port()).unwrap_or(0);

                // Step A2: 生成/复用本机独立 Root CA 与 *.zone 叶子证书（仅限私有域名，零全局 MITM）
                let zone_for_tls = cfg.dns.zone.clone();
                let tls_ready = tokio::task::spawn_blocking(move || {
                    let mat = tls::ensure_local_tls_material(&zone_for_tls)?;
                    let srv_cfg = tls::build_rustls_server_config(&mat)?;
                    Ok::<_, charon::CharonError>((mat, srv_cfg))
                })
                .await
                .ok()
                .and_then(|r| match r {
                    Ok(v) => Some(v),
                    Err(err) => {
                        platform::state::append_log(
                            "WARN",
                            &format!("初始化本地 HTTPS 证书失败，将仅启用 HTTP: {err}"),
                        );
                        None
                    }
                });

                let (https_listener, https_port, tls_server_cfg, ca_cert_path) =
                    if let Some((mat, srv_cfg)) = tls_ready {
                        match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
                            Ok(l) => {
                                let p = l.local_addr().map(|a| a.port()).unwrap_or(0);
                                (Some(l), Some(p), Some(srv_cfg), Some(mat.ca_cert_path))
                            }
                            Err(err) => {
                                platform::state::append_log(
                                    "WARN",
                                    &format!("绑定内部 HTTPS 空闲端口失败，将仅启用 HTTP: {err}"),
                                );
                                (None, None, None, None)
                            }
                        }
                    } else {
                        (None, None, None, None)
                    };

                // Step B: 私有 DNS 优先绑 15353，若冲突则自动回退系统分配空闲 UDP 端口
                let dns_socket = match UdpSocket::bind((cfg.dns.listen_ip, DEFAULT_DNS_PORT)).await {
                    Ok(s) => s,
                    Err(_) => match UdpSocket::bind((cfg.dns.listen_ip, 0)).await {
                        Ok(s) => s,
                        Err(err) => {
                            let msg = format!("绑定私有 DNS UDP 端口失败: {err}");
                            platform::state::append_log("ERROR", &msg);
                            set_ui_error(&ui_weak, "本地 DNS 端口分配失败，请查看日志");
                            return;
                        }
                    },
                };
                let dns_port = dns_socket
                    .local_addr()
                    .map(|a| a.port())
                    .unwrap_or(DEFAULT_DNS_PORT);

                // Step C: 自动探测 127.0.254.1..254 中 80/443 均空闲的回环地址
                let ferry_ip = tokio::task::spawn_blocking(platform::pick_available_ferry_ip)
                    .await
                    .unwrap_or(FERRY_LOOPBACK_IP);

                platform::state::append_log(
                    "INFO",
                    &format!(
                        "端口探测完成: dns=127.0.0.1:{dns_port}, internal_http=127.0.0.1:{http_port}, internal_https={https_port:?}, ferry_ip={ferry_ip}"
                    ),
                );

                // Step D: 单次管理员授权配置 Split DNS + 系统代理绕过 + 本地 Root CA 信任 + <ferry_ip>:80/443 转发桥
                let zone_clone = cfg.dns.zone.clone();
                let install_res = tokio::task::spawn_blocking(move || {
                    platform::enable_campus_channel(
                        &zone_clone,
                        Ipv4Addr::LOCALHOST,
                        dns_port,
                        ferry_ip,
                        http_port,
                        https_port,
                        ca_cert_path.as_deref(),
                        &exe_path,
                        true,
                    )
                })
                .await
                .unwrap_or_else(|e| Err(charon::CharonError::PlatformDns(e.to_string())));

                if let Err(err) = install_res {
                    let raw = err.to_string();
                    platform::state::append_log("ERROR", &format!("启用校园通道失败: {raw}"));
                    set_ui_error(&ui_weak, &summarize_line(&raw));
                    return;
                }

                // Step E: 先把本地两层服务（含 HTTPS 终结）跑起来，再探活 <ferry_ip>:80 / :443
                let (tx, rx) = watch::channel(false);
                *channel_shutdown.lock().unwrap() = Some(tx);

                let syncer = AtlasSyncer::new(
                    client.clone(),
                    registry.clone(),
                    cfg.dns.sync_interval,
                );
                syncer.sync_once(true).await;
                tokio::spawn(syncer.run_until_shutdown(rx.clone()));
                platform::spawn_proxy_bypass_guard(cfg.dns.zone.clone(), ferry_ip, rx.clone());

                let dns_server = PrivateDnsServer::new(
                    SocketAddr::from((cfg.dns.listen_ip, dns_port)),
                    cfg.dns.record_ttl_secs,
                    registry.clone(),
                    client.clone(),
                );
                let mut rx_http = rx.clone();
                let rx_https = rx.clone();
                tokio::spawn(async move {
                    let _ = dns_server.run_with_socket(dns_socket, rx).await;
                });

                let app = build_ferry_router(client.clone(), registry.clone());
                if let (Some(hl), Some(tcfg)) = (https_listener, tls_server_cfg) {
                    let app_https = app.clone();
                    tokio::spawn(async move {
                        tls::serve_https_ferry(hl, app_https, tcfg, rx_https).await;
                    });
                }

                let http_task = tokio::spawn(async move {
                    let _ = axum::serve(http_listener, app)
                        .with_graceful_shutdown(async move {
                            while rx_http.changed().await.is_ok() {
                                if *rx_http.borrow() {
                                    break;
                                }
                            }
                        })
                        .await;
                });

                let mut http_bridge_ready = false;
                let mut https_bridge_ready = false;
                for _ in 0..8 {
                    if !http_bridge_ready
                        && tokio::time::timeout(
                            Duration::from_millis(120),
                            TcpStream::connect((ferry_ip, 80)),
                        )
                        .await
                        .is_ok_and(|r| r.is_ok())
                    {
                        http_bridge_ready = true;
                    }
                    if https_port.is_some()
                        && !https_bridge_ready
                        && tokio::time::timeout(
                            Duration::from_millis(120),
                            TcpStream::connect((ferry_ip, 443)),
                        )
                        .await
                        .is_ok_and(|r| r.is_ok())
                    {
                        https_bridge_ready = true;
                    }
                    if http_bridge_ready && (https_port.is_none() || https_bridge_ready) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }

                let (portal_url, footer_msg) = if https_bridge_ready {
                    registry.set_ferry_mode(ferry_ip, true).await;
                    platform::state::append_log(
                        "INFO",
                        &format!(
                            "免端口 HTTPS/HTTP 通道已就绪: {ferry_ip}:443 -> {https_port:?}, {ferry_ip}:80 -> 127.0.0.1:{http_port}"
                        ),
                    );
                    (
                        format!("https://welcome.{}", cfg.dns.zone),
                        format!("已就绪（HTTPS）：https://welcome.{}", cfg.dns.zone),
                    )
                } else if http_bridge_ready {
                    registry.set_ferry_mode(ferry_ip, true).await;
                    platform::state::append_log(
                        "INFO",
                        &format!("免端口 80 通道已就绪: {ferry_ip}:80 -> 127.0.0.1:{http_port}"),
                    );
                    (
                        format!("http://welcome.{}", cfg.dns.zone),
                        format!("已就绪：直接访问 http://welcome.{}", cfg.dns.zone),
                    )
                } else {
                    registry.set_ferry_mode(Ipv4Addr::LOCALHOST, false).await;
                    platform::state::append_log(
                        "WARN",
                        &format!(
                            "{ferry_ip}:80/443 未能接管（可能被全局服务占用），已自动降级到 127.0.0.1:{http_port}"
                        ),
                    );
                    (
                        format!("http://welcome.{}:{http_port}", cfg.dns.zone),
                        format!("80/443 端口被占，已降级为 :{http_port} 访问"),
                    )
                };
                *active_portal_url.lock().unwrap() = portal_url;

                let pill = format_status_pill(&registry, true).await;
                let _ = slint::invoke_from_event_loop({
                    let ui_weak = ui_weak.clone();
                    move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_busy(false);
                            ui.set_channel_enabled(true);
                            ui.set_status_pill(pill.into());
                            ui.set_footer_error(false);
                            ui.set_footer_text(footer_msg.into());
                        }
                    }
                });

                let _ = http_task.await;
            });
        });
    }

    // 6. 点击顶部快捷入口打开浏览器
    {
        let active_portal_url = active_portal_url.clone();
        ui.on_open_portal(move || {
            let url = active_portal_url.lock().unwrap().clone();
            #[cfg(target_os = "macos")]
            let _ = Command::new("open").arg(&url).spawn();
            #[cfg(target_os = "linux")]
            let _ = Command::new("xdg-open").arg(&url).spawn();
            #[cfg(target_os = "windows")]
            let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
        });
    }

    // 7. 点击「查看日志」在系统文件管理器中定位到日志文件
    {
        ui.on_open_log_file(move || {
            let path = platform::state::init_log_file();
            #[cfg(target_os = "macos")]
            let _ = Command::new("open").args(["-R"]).arg(&path).spawn();
            #[cfg(target_os = "linux")]
            if let Some(dir) = path.parent() {
                let _ = Command::new("xdg-open").arg(dir).spawn();
            }
            #[cfg(target_os = "windows")]
            let _ = Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn();
        });
    }

    ui.run()?;

    // 窗口退出时优雅停止后台两层服务并让免端口 80 桥自动退出
    if let Some(tx) = channel_shutdown.lock().unwrap().take() {
        let _ = tx.send(true);
    }
    platform::stop_port_bridge_silently();
    platform::state::append_log("INFO", "Charon GUI 正常退出");
    Ok(())
}

fn set_ui_error(ui_weak: &slint::Weak<CharonWindow>, msg: &str) {
    let ui_weak = ui_weak.clone();
    let msg = msg.to_string();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_busy(false);
            ui.set_channel_enabled(false);
            ui.set_footer_error(true);
            ui.set_footer_text(msg.into());
        }
    });
}

fn summarize_line(raw: &str) -> String {
    let first = raw
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("发生未知错误")
        .trim();
    let stripped = first
        .strip_prefix("系统 Split DNS 配置错误: ")
        .or_else(|| first.strip_prefix("校园登录失败: "))
        .unwrap_or(first);
    let chars: Vec<char> = stripped.chars().collect();
    if chars.len() > 34 {
        format!("{}…", chars[..33].iter().collect::<String>())
    } else {
        stripped.to_string()
    }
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
    let syncer = AtlasSyncer::new(client, registry.clone(), Duration::from_secs(15));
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
                RequestAdvice::Proxy => "校外通道",
            };
            if channel_enabled {
                format!("● 已开启 · {mode} · {n} 台节点在线")
            } else {
                format!("通道未开 · {mode} · {n} 台节点在线")
            }
        }
        None => {
            if channel_enabled {
                "● 通道运行中 · 正在同步 Atlas".to_string()
            } else {
                "通道未开 · 等待连接 Atlas".to_string()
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
