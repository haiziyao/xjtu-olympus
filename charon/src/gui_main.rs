use std::sync::{Arc, Mutex};
use std::time::Instant;

use charon::{CharonClient, CharonConfig, CharonRequest, build_proxy_router};
use slint::ComponentHandle;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "charon=info".into()),
        )
        .init();

    // 独立单线程 Tokio 后台运行时，避免阻塞 Slint 主 UI 事件循环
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
    let client = CharonClient::new(cfg)?;
    let proxy_shutdown: Arc<Mutex<Option<oneshot::Sender<()>>>> = Arc::new(Mutex::new(None));

    let ui = CharonWindow::new()?;

    // 1. 登录回调（CAS -> WebVPN）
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

    // 2. 一键实测访问香橙派 (/health)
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

    // 3. 启动 / 停止本地摆渡代理 (127.0.0.1:10800)
    {
        let ui_weak = ui.as_weak();
        let client = client.clone();
        let rt = rt_handle.clone();
        let proxy_shutdown = proxy_shutdown.clone();
        ui.on_toggle_proxy(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_proxy_running() {
                if let Some(tx) = proxy_shutdown.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                ui.set_proxy_running(false);
                ui.set_status_error(false);
                ui.set_status_text("本地摆渡代理已停止".into());
                return;
            }

            let listen = ui.get_proxy_addr().to_string();
            let ui_weak = ui.as_weak();
            let client = client.clone();
            let proxy_shutdown = proxy_shutdown.clone();
            rt.spawn(async move {
                match TcpListener::bind(&listen).await {
                    Ok(listener) => {
                        let (tx, rx) = oneshot::channel::<()>();
                        *proxy_shutdown.lock().unwrap() = Some(tx);
                        let _ = slint::invoke_from_event_loop({
                            let ui_weak = ui_weak.clone();
                            let listen = listen.clone();
                            move || {
                                if let Some(ui) = ui_weak.upgrade() {
                                    ui.set_proxy_running(true);
                                    ui.set_status_error(false);
                                    ui.set_status_text(
                                        format!("本地摆渡代理已启动：http://{listen}").into(),
                                    );
                                }
                            }
                        });
                        let app = build_proxy_router(client);
                        let _ = axum::serve(listener, app)
                            .with_graceful_shutdown(async move {
                                let _ = rx.await;
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_proxy_running(false);
                                ui.set_status_error(true);
                                ui.set_status_text(format!("启动本地代理失败：{err}").into());
                            }
                        });
                    }
                }
            });
        });
    }

    ui.run()?;
    Ok(())
}
