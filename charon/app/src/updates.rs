//! Version and update controls. WebView input never supplies a URL or installer.
use std::{
    fs,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Manager};

const RELEASES: &str = "https://github.com/haiziyao/xjtu-olympus/releases";
const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));
const DISABLED: &str = "disable-auto-updates";
const STAMP: &str = "last-update-check";

#[derive(serde::Serialize)]
pub struct Status {
    version: &'static str,
    supported: bool,
    automatic: bool,
    checked: Option<String>,
    result: String,
}

fn directory(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_local_data_dir()
        .map_err(|_| "无法定位更新配置".into())
}

fn automatic(dir: &Path) -> bool {
    SUPPORTED && matches!(dir.join(DISABLED).try_exists(), Ok(false))
}

fn status(dir: &Path) -> Status {
    let stamp = dir.join(STAMP);
    let checked = fs::symlink_metadata(&stamp)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| m.modified().ok())
        .map(|t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%m-%d %H:%M")
                .to_string()
        });
    let result = if checked.is_some() {
        fs::read_to_string(stamp)
            .ok()
            .and_then(|s| {
                let (version, msg) = s.split_once('\n')?;
                (version == env!("CARGO_PKG_VERSION")).then(|| msg.to_string())
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    Status {
        version: env!("CARGO_PKG_VERSION"),
        supported: SUPPORTED,
        automatic: automatic(dir),
        checked,
        result,
    }
}

#[tauri::command]
pub fn update_status(app: AppHandle) -> Result<Status, String> {
    Ok(status(&directory(&app)?))
}

fn set_auto(dir: &Path, enabled: bool) -> std::io::Result<()> {
    let file = dir.join(DISABLED);
    if enabled {
        match fs::remove_file(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    } else {
        fs::create_dir_all(dir)?;
        tempfile::NamedTempFile::new_in(dir)?.persist(file)?;
        Ok(())
    }
}

#[tauri::command]
pub fn set_update_auto(app: AppHandle, enabled: bool) -> Result<Status, String> {
    if !SUPPORTED {
        return Err("此平台仅支持手动下载".into());
    }
    let dir = directory(&app)?;
    set_auto(&dir, enabled).map_err(|_| "无法保存自动更新设置")?;
    Ok(status(&dir))
}

#[tauri::command]
pub fn open_releases() -> Result<(), String> {
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("/usr/bin/open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    let mut child = command
        .arg(RELEASES)
        .spawn()
        .map_err(|_| "无法打开浏览器")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[tauri::command]
pub async fn check_updates(app: AppHandle) -> Result<Status, String> {
    #[cfg(any(windows, target_os = "macos"))]
    signed::check(&app, true).await?;
    #[cfg(not(any(windows, target_os = "macos")))]
    open_releases()?;
    update_status(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_update_preferences_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        assert_eq!(status(path).automatic, SUPPORTED);
        set_auto(path, false).unwrap();
        assert!(!status(path).automatic);
        set_auto(path, true).unwrap();
        assert_eq!(status(path).automatic, SUPPORTED);
        fs::write(path.join(STAMP), "0.0.0\nold").unwrap();
        assert!(status(path).result.is_empty());
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub use signed::schedule;

#[cfg(any(windows, target_os = "macos"))]
mod signed {
    use super::*;
    use crate::{AppState, stop_for_logout};
    use std::{
        io::Write,
        sync::atomic::Ordering,
        time::{Duration, SystemTime},
    };
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    use tauri_plugin_updater::{Update, UpdaterExt};
    static CHECK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    const INTERVAL: Duration = Duration::from_secs(6 * 3600);

    fn foreground(app: &AppHandle) -> bool {
        app.get_webview_window("main").is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
        })
    }

    fn remaining(stamp: &Path, now: SystemTime) -> Duration {
        let elapsed = std::fs::symlink_metadata(stamp)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok());
        INTERVAL.saturating_sub(elapsed.unwrap_or(INTERVAL))
    }

    pub fn schedule(app: AppHandle) {
        if cfg!(debug_assertions) {
            return;
        }
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            loop {
                if foreground(&app) {
                    let _ = check(&app, false).await;
                }
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    fn record(dir: &Path, msg: &str) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        write!(tmp, "{}\n{msg}", env!("CARGO_PKG_VERSION"))?;
        tmp.persist(dir.join(STAMP))?;
        Ok(())
    }

    fn endpoints() -> Result<Vec<url::Url>, String> {
        let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .map_err(|_| "无法读取更新配置")?;
        serde_json::from_value::<tauri_plugin_updater::Config>(config["plugins"]["updater"].clone())
            .map(|cfg| cfg.endpoints)
            .map_err(|_| "更新地址不可用".into())
    }

    async fn query(app: &AppHandle, endpoint: url::Url) -> Result<Option<Update>, ()> {
        let host = endpoint.host_str().map(str::to_owned);
        let updater = app
            .updater_builder()
            .endpoints(vec![endpoint])
            .map_err(|_| ())?
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|_| ())?;
        let release = tokio::time::timeout(Duration::from_secs(15), updater.check())
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if let Some(item) = &release
            && (item.download_url.scheme() != "https"
                || item.download_url.host_str() != host.as_deref())
        {
            return Err(());
        }
        Ok(release)
    }

    pub(super) async fn check(app: &AppHandle, manual: bool) -> Result<(), String> {
        let _guard = CHECK.try_lock().map_err(|_| "更新检查正在进行中")?;
        let dir = directory(app)?;
        if !manual
            && (!automatic(&dir) || !remaining(&dir.join(STAMP), SystemTime::now()).is_zero())
        {
            return Ok(());
        }
        let save = |msg: &str| record(&dir, msg).map_err(|_| "无法保存更新检查记录");
        save("上次检查未完成")?;
        for source in endpoints()? {
            match query(app, source).await {
                Ok(None) => return Ok(save("当前已是最新版本")?),
                Ok(Some(update)) => {
                    save(&format!("发现新版本 {}", update.version))?;
                    if foreground(app) && (manual || automatic(&dir)) {
                        offer(app, update).await;
                    }
                    return Ok(());
                }
                Err(()) => continue,
            }
        }
        save("检查失败，请稍后重试")?;
        Err("阿里云和 GitHub 更新检查均失败，请稍后重试".into())
    }

    // A mirror switch never changes the version or signature the user approved.
    async fn download(app: &AppHandle, update: &Update) -> Option<Vec<u8>> {
        if let Ok(bytes) = update.download(|_, _| {}, || {}).await {
            return Some(bytes);
        }
        for source in endpoints().ok()? {
            if source.host_str() == update.download_url.host_str() {
                continue;
            }
            if let Ok(Some(other)) = query(app, source).await
                && other.version == update.version
                && other.signature == update.signature
                && let Ok(bytes) = other.download(|_, _| {}, || {}).await
            {
                return Some(bytes);
            }
        }
        None
    }

    async fn offer(app: &AppHandle, update: Update) {
        #[cfg(target_os = "macos")]
        if let Err(reason) = crate::mac_install::before_update() {
            report(app, reason);
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
        .message(format!("发现 Charon {}。确认后将下载并验证签名，停止当前接入，安装并重启应用。请先保存正在进行的工作。", update.version))
        .title("Charon 更新")
        .buttons(MessageDialogButtons::OkCancelCustom("更新并重启".into(), "稍后".into()))
        .show(move |ok| { let _ = tx.send(ok); });
        if !rx.await.unwrap_or(false) {
            return;
        }

        // Download verifies both the archive and its signed version before we
        // interrupt browser access. On Windows install() can exit the process.
        let Some(bytes) = download(app, &update).await else {
            notify(app, "下载或签名验证失败，当前版本和接入保持不变。");
            return;
        };
        let state = app.state::<AppState>();
        if state.exiting.swap(true, Ordering::AcqRel) {
            return;
        }
        let was_active = state.service().active();
        if stop_for_logout(&state).await.is_err()
            || (was_active && !state.service().status.error.is_empty())
        {
            state.exiting.store(false, Ordering::Release);
            notify(app, "未能确认接入已停止，本次更新已取消。");
            return;
        }
        let result = tauri::async_runtime::spawn_blocking(move || update.install(bytes)).await;
        let reason = match result {
            Ok(Ok(())) => app.restart(),
            Ok(Err(tauri_plugin_updater::Error::Io(e))) => {
                format!("安装失败，文件操作错误（{}）。", e.kind())
            }
            Ok(Err(_)) => "安装失败，更新器未能安装已下载的版本。".to_string(),
            Err(_) => "安装任务意外中断。".to_string(),
        };
        state.exiting.store(false, Ordering::Release);
        let hint = if was_active {
            "浏览器接入已停止，可在概览中重新启动。"
        } else {
            ""
        };
        report(app, &format!("{reason}{hint}请从官网下载并手动安装。"));
    }

    fn report(app: &AppHandle, text: &str) {
        if let Ok(dir) = directory(app) {
            let _ = record(&dir, text);
        }
        notify(app, text);
    }

    fn notify(app: &AppHandle, text: &str) {
        app.dialog().message(text).title("Charon 更新").show(|_| {});
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn release_requires_signed_version_and_https() {
            let json: serde_json::Value =
                serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
            assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
            let config: tauri_plugin_updater::Config =
                serde_json::from_value(json["plugins"]["updater"].clone()).unwrap();
            assert!(config.require_signed_version);
            assert!(!config.pubkey.trim().is_empty());
            assert!(!config.allow_downgrades);
            assert!(!config.dangerous_accept_invalid_certs);
            assert!(!config.dangerous_accept_invalid_hostnames);
            assert_eq!(config.endpoints.len(), 2);
            let sources = endpoints().unwrap();
            assert_eq!(
                sources[0].as_str(),
                "https://xjtu-launcher.cn/download/v0.0.0/Charon-latest.json"
            );
            assert_eq!(sources[1].host_str(), Some("github.com"));
            assert!(config.endpoints.iter().all(|url| url.scheme() == "https"));
        }

        #[test]
        fn attempt_limits_survive_restart_and_clock_changes() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("stamp");
            assert_eq!(remaining(&path, SystemTime::now()), Duration::ZERO);
            std::fs::write(&path, "").unwrap();
            let last = path.metadata().unwrap().modified().unwrap();
            assert_eq!(remaining(&path, last), INTERVAL);
            assert_eq!(remaining(&path, last + INTERVAL), Duration::ZERO);
            assert_eq!(
                remaining(&path, last - Duration::from_secs(1)),
                Duration::ZERO
            );
        }
    }
}
