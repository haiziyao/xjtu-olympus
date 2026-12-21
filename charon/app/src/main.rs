#![deny(unsafe_code)]
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#[cfg(target_os = "macos")]
mod mac_install;
mod session;
mod tray;
mod updates;
use charon_app::{
    DesktopSession, desktop,
    logs::{self as archive, Channel, Entry, Logs},
};
use serde::Serialize;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{LogicalSize, Manager, State};
use tokio::sync::oneshot;

#[derive(Debug, Serialize, Clone)]
struct Status {
    phase: &'static str,
    address: String,
    error: String,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            phase: "off",
            address: String::new(),
            error: String::new(),
        }
    }
}
#[derive(Default)]
struct Service {
    status: Status,
    stop: Option<oneshot::Sender<()>>,
}
impl Service {
    fn active(&self) -> bool {
        self.status.phase != "off"
    }
    fn request_stop(&mut self) {
        if let Some(tx) = self.stop.take() {
            self.status.phase = "stopping";
            let _ = tx.send(());
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    fn begin(&mut self) -> Result<oneshot::Receiver<()>, String> {
        if self.active() {
            return Err("正在接入或已经运行，请勿重复启动".into());
        }
        let (tx, rx) = oneshot::channel();
        self.stop = Some(tx);
        self.status = Status {
            phase: "starting",
            ..Default::default()
        };
        Ok(rx)
    }
}

struct AppState {
    account: tokio::sync::Mutex<Option<(String, Arc<DesktopSession>)>>,
    service: Mutex<Service>,
    probing: AtomicBool,
    cancel_probe: Mutex<Option<oneshot::Sender<()>>>,
    browser_logs: Logs,
    checks: Logs,
    exiting: AtomicBool,
}
impl AppState {
    fn service(&self) -> std::sync::MutexGuard<'_, Service> {
        self.service.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn stop(&self) {
        if let Some(cancel) = self.cancel_probe.lock().unwrap().take() {
            let _ = cancel.send(());
        }
        self.service().request_stop();
    }
}
async fn stop_for_logout(state: &AppState) -> Result<(), String> {
    state.stop();
    tokio::time::timeout(Duration::from_secs(42), async {
        while state.service().active() || state.probing.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| "服务仍在清理，请稍后再试".to_string())
}
#[tauri::command]
fn browser_status(state: State<'_, AppState>) -> Status {
    state.service().status.clone()
}

#[tauri::command]
async fn start_browser(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Status, String> {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, state);
        Err("当前平台尚未支持系统接入，未修改网络设置".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let account = state.account.lock().await;
        let session = account.as_ref().ok_or("请先登录")?.1.clone();
        let (stop, status) = {
            let mut service = state.service();
            if state.exiting.load(Ordering::Acquire) {
                return Err("应用正在退出".into());
            }
            (service.begin()?, service.status.clone())
        };
        let logs = state.browser_logs.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            let result = session
                .browser(
                    logs,
                    |address| {
                        let mut s = state.service();
                        if s.status.phase == "starting" {
                            s.status.phase = "on";
                            s.status.address = address;
                        }
                    },
                    stop,
                )
                .await;
            let mut s = state.service();
            s.stop = None;
            s.status = Status {
                error: result.err().unwrap_or_default(),
                ..Default::default()
            };
        });
        Ok(status)
    }
}
#[tauri::command]
fn stop_browser(state: State<'_, AppState>) -> Status {
    let mut s = state.service();
    s.request_stop();
    s.status.clone()
}

#[derive(Serialize)]
struct Site {
    domain: String,
    instances: usize,
    supported: bool,
    healthy: Option<bool>,
    channel: &'static str,
    ms: Option<u64>,
}
#[derive(Serialize)]
struct Report {
    sites: Vec<Site>,
    warning: String,
}

struct ProbeGuard<'a>(&'a AppState);
impl Drop for ProbeGuard<'_> {
    fn drop(&mut self) {
        self.0.cancel_probe.lock().unwrap().take();
        self.0.probing.store(false, Ordering::Release);
    }
}

fn site_status(site: desktop::Site, entries: &[Entry]) -> Site {
    let first = entries.iter().find(|e| e.domain == site.domain);
    let healthy = first.map(|entry| entry.status.is_some_and(desktop::reachable));
    let channel = match first.map(|r| r.channel) {
        Some(Channel::Direct) => "直连",
        Some(Channel::WebVPN) => "WebVPN",
        _ => "—",
    };
    Site {
        domain: site.domain,
        instances: site.instances,
        supported: site.supported,
        healthy,
        channel,
        ms: first.map(|r| r.elapsed_ms),
    }
}
#[tauri::command]
async fn catalog_sites(state: State<'_, AppState>) -> Result<Vec<Site>, String> {
    let session = state
        .account
        .lock()
        .await
        .as_ref()
        .ok_or("请先登录")?
        .1
        .clone();
    Ok(session
        .cached_catalog()
        .await?
        .into_iter()
        .map(|site| site_status(site, &[]))
        .collect())
}
#[tauri::command]
async fn probe(state: State<'_, AppState>) -> Result<Report, String> {
    let account = state.account.lock().await;
    let session = account.as_ref().ok_or("请先登录")?.1.clone();
    if state.probing.swap(true, Ordering::AcqRel) {
        return Err("服务检测进行中".into());
    }
    let _guard = ProbeGuard(&state);
    let (cancel, stop) = oneshot::channel();
    *state.cancel_probe.lock().unwrap() = Some(cancel);
    drop(account);
    let previous = state
        .checks
        .query(Default::default())
        .first()
        .map_or(0, |e| e.id);
    tokio::select! {
        _=stop=>Err("检测已取消".into()),
        result=async{
            let (catalog,result)=session.probe_catalog(state.checks.clone()).await?;
            let warning=result.err().unwrap_or_default();
            let mut entries=state.checks.query(Default::default());
            entries.retain(|e|e.id>previous);
            let sites=catalog.into_iter().map(|site|site_status(site,&entries)).collect();
            Ok(Report{sites,warning})
        }=>result
    }
}
#[tauri::command]
async fn logs(state: State<'_, AppState>) -> Result<Vec<Entry>, String> {
    let account = state.account.lock().await;
    account.as_ref().ok_or("请先登录")?;
    let mut data = state.browser_logs.query(Default::default());
    data.extend(state.checks.query(Default::default()));
    data.sort_by_cached_key(|entry| {
        std::cmp::Reverse(chrono::DateTime::parse_from_rfc3339(&entry.started_utc).ok())
    });
    Ok(data)
}
#[tauri::command]
fn clear_view() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}
#[tauri::command]
async fn delete_logs(state: State<'_, AppState>) -> Result<(), String> {
    let account = state.account.lock().await;
    account.as_ref().ok_or("请先登录")?;
    if state.service().active() || state.probing.load(Ordering::Acquire) {
        return Err("删除归档前请停止浏览器接入并等待检测完成".into());
    }
    let logs = state.browser_logs.clone();
    let checks = state.checks.clone();
    tokio::task::spawn_blocking(move || logs.clear().and_then(|_| checks.clear()))
        .await
        .map_err(|_| "清理日志任务异常")?
        .map_err(|_| "未能完全清理日志，请检查目录权限".into())
}

#[tauri::command]
async fn resize_view(window: tauri::WebviewWindow, dashboard: bool) -> Result<(), String> {
    let err = |e: tauri::Error| e.to_string();
    if window.is_maximized().map_err(err)? {
        window.unmaximize().map_err(err)?;
    }
    window.set_resizable(true).map_err(err)?;
    let (width, height) = if dashboard {
        (1160., 730.)
    } else {
        (810., 410.)
    };
    window
        .set_min_size(dashboard.then(|| LogicalSize::new(1000., 650.)))
        .map_err(err)?;
    window
        .set_size(LogicalSize::new(width, height))
        .map_err(err)?;
    window.set_resizable(dashboard).map_err(err)?;
    window.center().map_err(err)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = archive::default_dir()?;
    std::fs::create_dir_all(&dir)?;
    let instance = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".app.lock"))?;
    if instance.try_lock().is_err() {
        return Ok(());
    }
    let state = AppState {
        account: Default::default(),
        service: Default::default(),
        probing: false.into(),
        cancel_probe: Default::default(),
        browser_logs: Logs::open(dir.clone())?,
        checks: Logs::open(dir.join("Checks"))?,
        exiting: false.into(),
    };
    let context = tauri::generate_context!();
    #[cfg(windows)]
    {
        // Use the same shell identity as the installed Start menu shortcut.
        let id = windows::core::HSTRING::from(context.config().identifier.as_str());
        // SAFETY: id owns a NUL-terminated UTF-16 string for the duration of this call.
        #[allow(unsafe_code)]
        unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&id)?;
        }
    }
    let builder = tauri::Builder::default();
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build());
    let app = builder
        .manage(state)
        .setup(|app| {
            #[cfg(any(windows, target_os = "macos"))]
            updates::schedule(app.handle().clone());
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                window.set_skip_taskbar(false)?;
                window.set_icon(tauri::include_image!("icons/icon.png"))?;
            }
            if let Err(err) = tray::setup(app.handle()) {
                eprintln!("无法创建托盘：{err}")
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            resize_view,
            updates::update_status,
            updates::set_update_auto,
            updates::check_updates,
            updates::open_releases,
            session::bootstrap,
            session::login,
            session::logout,
            session::save_account,
            session::set_auto_login,
            session::set_autostart,
            session::save_atlas,
            tray::enter_service,
            browser_status,
            start_browser,
            stop_browser,
            probe,
            catalog_sites,
            logs,
            clear_view,
            delete_logs
        ])
        .build(context)?;
    app.run(move |app, event| {
        let state = app.state::<AppState>();
        match event {
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } => {
                let _ = tray::restore(app);
            }
            tauri::RunEvent::ExitRequested { api, .. } if state.service().active() => {
                api.prevent_exit();
                if !state.exiting.swap(true, Ordering::AcqRel) {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let state = app.state::<AppState>();
                        if stop_for_logout(&state).await.is_ok() {
                            app.exit(0)
                        } else {
                            state.exiting.store(false, Ordering::Release);
                            let _ = tray::restore(&app);
                        }
                    });
                }
            }
            tauri::RunEvent::Exit => state.stop(),
            _ => {}
        }
    });
    Ok(())
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;
    #[test]
    fn single_start_and_idempotent_stop() {
        let mut s = Service::default();
        let mut rx = s.begin().unwrap();
        assert!(s.begin().is_err());
        s.request_stop();
        s.request_stop();
        assert_eq!(rx.try_recv(), Ok(()));
        assert_eq!(s.status.phase, "stopping");
        assert!(s.begin().is_err());
    }
}
