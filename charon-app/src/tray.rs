//! Service mode changes window visibility only. The session, browser listener,
//! and exit cleanup stay owned by the application.
use tauri::{
    AppHandle, Manager,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

const ID: &str = "charon-service";
const SHOW: &str = "charon-show";
const EXIT: &str = "charon-exit";

fn tray_error(e: tauri::Error) -> String {
    format!("系统托盘操作失败：{e}")
}

pub fn setup(app: &AppHandle) -> Result<(), String> {
    let icon = app.default_window_icon().ok_or("未找到 Charon 图标")?;
    let show =
        MenuItem::with_id(app, SHOW, "显示 Charon", true, None::<&str>).map_err(tray_error)?;
    let separator = PredefinedMenuItem::separator(app).map_err(tray_error)?;
    let quit =
        MenuItem::with_id(app, EXIT, "退出 Charon", true, None::<&str>).map_err(tray_error)?;
    let menu = Menu::with_items(app, &[&show, &separator, &quit]).map_err(tray_error)?;
    let tray = TrayIconBuilder::with_id(ID)
        .icon(icon.clone())
        .tooltip("Charon · 服务模式")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            SHOW => show_or_report(app),
            EXIT => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show_or_report(tray.app_handle());
            }
        })
        .build(app)
        .map_err(tray_error)?;
    tray.set_visible(false).map_err(tray_error)
}

fn show_or_report(app: &AppHandle) {
    if let Err(error) = restore(app) {
        eprintln!("{error}");
    }
}

pub fn restore(app: &AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("找不到 Charon 主窗口")?;
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Regular)
        .map_err(tray_error)?;
    window.show().map_err(tray_error)?;
    window.unminimize().map_err(tray_error)?;
    window.set_focus().map_err(tray_error)?;
    if let Some(tray) = app.tray_by_id(ID) {
        tray.set_visible(false).map_err(tray_error)?;
    }
    Ok(())
}

// Linux AppIndicator can silently accept an icon without a panel to show it.
// Never hide the only window unless a StatusNotifier host is registered.
#[cfg(target_os = "linux")]
fn has_tray_host() -> bool {
    std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--reply-timeout=1000",
            "--dest=org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.freedesktop.DBus.Properties.Get",
            "string:org.kde.StatusNotifierWatcher",
            "string:IsStatusNotifierHostRegistered",
        ])
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("boolean true")
        })
}

#[tauri::command]
pub fn enter_service(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("找不到 Charon 主窗口")?;
    let tray = app.tray_by_id(ID).ok_or("系统托盘不可用，已保留主窗口")?;
    #[cfg(target_os = "linux")]
    if !has_tray_host() {
        return Err("未检测到可用的系统托盘，已保留主窗口".into());
    }
    tray.set_visible(true).map_err(tray_error)?;
    #[cfg(target_os = "macos")]
    if !matches!(tray.rect(), Ok(Some(_))) {
        let _ = tray.set_visible(false);
        return Err("无法显示菜单栏图标，已保留主窗口".into());
    }
    if let Err(error) = window.hide() {
        let _ = tray.set_visible(false);
        return Err(tray_error(error));
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = app.set_activation_policy(tauri::ActivationPolicy::Accessory) {
        show_or_report(&app);
        return Err(tray_error(error));
    }
    Ok(())
}
