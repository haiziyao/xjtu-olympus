//! Only the Rust host may request a signed desktop update.
use crate::{AppState, stop_for_logout};
use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, SystemTime},
};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_updater::{Update, UpdaterExt};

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
        let Ok(dir) = app.path().app_local_data_dir() else {
            return;
        };
        let stamp = dir.join("last-update-check");
        // One task per app. Persist the attempt before contacting either server,
        // so a network error or restart cannot turn into a tight retry loop.
        tokio::time::sleep(Duration::from_secs(12)).await;
        loop {
            if !foreground(&app) {
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
            let delay = remaining(&stamp, SystemTime::now());
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                continue;
            }
            if std::fs::create_dir_all(&dir).is_err()
                || tempfile::NamedTempFile::new_in(&dir)
                    .and_then(|tmp| tmp.persist(&stamp).map_err(|e| e.error))
                    .is_err()
            {
                return;
            }
            if let Ok(updater) = app
                .updater_builder()
                .timeout(Duration::from_secs(300))
                .build()
                && let Ok(Ok(Some(update))) =
                    tokio::time::timeout(Duration::from_secs(30), updater.check()).await
                && update.download_url.scheme() == "https"
                && foreground(&app)
            {
                offer(&app, update).await;
            }
            tokio::time::sleep(INTERVAL).await;
        }
    });
}

async fn offer(app: &AppHandle, update: Update) {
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
    let Ok(bytes) = update.download(|_, _| {}, || {}).await else {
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
    if tauri::async_runtime::spawn_blocking(move || update.install(bytes))
        .await
        .is_ok_and(|result| result.is_ok())
    {
        app.restart();
    }
    state.exiting.store(false, Ordering::Release);
    notify(
        app,
        "安装失败。请从 GitHub Releases 手动更新，或重新启动接入。",
    );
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
        assert!(!config.endpoints.is_empty());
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
