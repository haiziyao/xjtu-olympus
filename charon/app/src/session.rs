//! 登录凭据只由 Rust 端读取，WebView 不持有从本地配置取出的密码。
#[path = "../../shared/autostart.rs"]
mod autostart;
#[path = "../../shared/credentials.rs"]
mod credentials;

use charon_runtime::{DesktopSession, desktop};
use credentials::Mode;
use std::{sync::Arc, time::Duration};
use tokio::{task::spawn_blocking, time::timeout};
use zeroize::Zeroizing;

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
) -> Result<T, String> {
    spawn_blocking(job)
        .await
        .map_err(|_| "系统设置操作未完成")?
        .map_err(str::to_owned)
}

async fn authenticate(username: &str, password: &str) -> Result<Arc<DesktopSession>, String> {
    if username.is_empty() || username.contains(['\n', '\r']) || password.is_empty() {
        return Err("请输入学号 / 工号和密码".into());
    }
    let session = timeout(
        Duration::from_secs(60),
        DesktopSession::login(username, password.to_owned()),
    )
    .await
    .map_err(|_| "登录超时，请检查网络")??;
    Ok(Arc::new(session))
}

fn stored() -> Result<(String, Zeroizing<String>), &'static str> {
    if !matches!(credentials::mode(), Mode::Remember | Mode::Automatic) {
        return Err("请先保存登录凭据");
    }
    let (name, password) = credentials::load()?;
    Ok((name, Zeroizing::new(password)))
}

use crate::AppState;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::State;
type Account = Option<(String, Arc<DesktopSession>)>;
type Response = Result<Preferences, String>;
static BOOTSTRAPPED: AtomicBool = AtomicBool::new(false);

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preferences {
    username: String,
    remember: bool,
    has_saved: bool,
    automatic: bool,
    autostart: bool,
    atlas_address: String,
    warning: String,
    logged_in: bool,
}

fn warn(message: &mut String, text: &str) {
    if !message.is_empty() {
        message.push('。');
    }
    message.push_str(text);
}

async fn preferences(account: &Account, warning: String) -> Response {
    status(account, warning, FileRead::Pending).await
}

// Reuse the result of the initial read after automatic login.
enum FileRead {
    Pending,
    Unavailable,
    Found(String),
}

async fn status(account: &Account, mut warning: String, attempted: FileRead) -> Response {
    let current = account.as_ref().map(|(name, _)| name.clone());
    blocking(move || {
        let logged_in = current.is_some();
        let mode = credentials::try_mode().unwrap_or_else(|e| {
            warn(&mut warning, e);
            Mode::Off
        });
        let mut saved = matches!(mode, Mode::Automatic | Mode::Remember);
        let username = match (current, attempted) {
            (Some(user), _) => user,
            (None, FileRead::Found(name)) => name,
            (None, FileRead::Unavailable) => {
                saved = false;
                String::new()
            }
            (None, FileRead::Pending) if saved => match stored() {
                Ok((name, _)) => name,
                Err(msg) => {
                    warn(&mut warning, msg);
                    saved = false;
                    String::new()
                }
            },
            (None, FileRead::Pending) => String::new(),
        };
        let autostart = autostart::enabled().unwrap_or_else(|_| {
            warn(&mut warning, "无法读取开机自启动状态");
            false
        });
        let atlas_address = desktop::atlas_address().unwrap_or_else(|msg| {
            warn(&mut warning, &msg);
            String::new()
        });
        Ok(Preferences {
            username,
            remember: saved || (!logged_in && mode == Mode::First),
            has_saved: saved,
            automatic: saved && mode == Mode::Automatic,
            autostart,
            atlas_address,
            warning,
            logged_in,
        })
    })
    .await
}

fn require_user(account: &Account) -> Result<&str, String> {
    account
        .as_ref()
        .map(|(name, _)| name.as_str())
        .ok_or_else(|| "请先登录".to_string())
}

fn check_name(current: &str, requested: &str) -> Result<(), String> {
    if current != requested.trim() {
        return Err("账号不一致，请先退出登录再切换账号".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn bootstrap(state: State<'_, AppState>, app: tauri::AppHandle) -> Response {
    let mut account = state.account.lock().await;
    let mut warning = String::new();
    let mut attempted = FileRead::Pending;
    if !BOOTSTRAPPED.swap(true, Ordering::AcqRel)
        && account.is_none()
        && credentials::mode() == Mode::Automatic
    {
        let result = async {
            attempted = FileRead::Unavailable;
            let (name, password) = blocking(stored).await?;
            attempted = FileRead::Found(name.clone());
            let session = authenticate(&name, &password).await?;
            Ok::<_, String>((name, session))
        }
        .await;
        match result {
            Ok(active) => {
                *account = Some(active);
                if std::env::args_os().nth(1).as_deref()
                    == Some(std::ffi::OsStr::new("--autostart"))
                    && let Err(err) = crate::tray::enter_service(app)
                {
                    warn(&mut warning, &err);
                }
            }
            Err(err) => {
                warn(&mut warning, &err);
                match blocking(|| credentials::automatic(false)).await {
                    Ok(()) => warn(&mut warning, "自动登录已关闭，请手动登录"),
                    Err(msg) => warn(&mut warning, &msg),
                }
            }
        }
    }
    status(&account, warning, attempted).await
}

#[tauri::command]
pub async fn login(
    state: State<'_, AppState>,
    username: String,
    password: String,
    remember: bool,
) -> Response {
    let mut password = Zeroizing::new(password);
    let mut account = state.account.lock().await;
    if account.is_some() {
        return Err("当前已登录".into());
    }
    let username = username.trim().to_owned();
    let from_store = password.is_empty();
    if from_store {
        let (name, saved) = blocking(stored).await?;
        check_name(&name, &username)?;
        password = saved;
    }
    let session = authenticate(&username, &password).await?;
    let name = username.clone();
    let result = blocking(move || {
        if !remember {
            credentials::forget(false)
        } else if from_store {
            Ok(())
        } else {
            credentials::save(&name, &password, false)
        }
    })
    .await;
    *account = Some((username, session));
    preferences(&account, result.err().unwrap_or_default()).await
}

#[tauri::command]
pub async fn logout(state: State<'_, AppState>) -> Response {
    let mut account = state.account.lock().await;
    require_user(&account)?;
    crate::stop_for_logout(&state).await?;
    *account = None;
    let warning = blocking(|| credentials::forget(true))
        .await
        .err()
        .unwrap_or_default();
    preferences(&account, warning).await
}

#[tauri::command]
pub async fn save_account(
    state: State<'_, AppState>,
    username: String,
    password: String,
    remember: bool,
) -> Response {
    let password = Zeroizing::new(password);
    let account = state.account.lock().await;
    let current = require_user(&account)?;
    check_name(current, &username)?;
    if remember {
        authenticate(current, &password).await?;
        let name = current.to_owned();
        blocking(move || {
            credentials::save(&name, &password, credentials::mode() == Mode::Automatic)
        })
        .await?;
    } else {
        let warning = blocking(|| credentials::forget(false))
            .await
            .err()
            .unwrap_or_default();
        return preferences(&account, warning).await;
    }
    preferences(&account, String::new()).await
}

#[tauri::command]
pub async fn set_auto_login(state: State<'_, AppState>, enabled: bool) -> Response {
    let account = state.account.lock().await;
    let current = require_user(&account)?;
    if enabled {
        let (name, _) = blocking(stored).await?;
        check_name(current, &name)?;
    }
    if enabled || credentials::mode() == Mode::Automatic {
        blocking(move || credentials::automatic(enabled)).await?;
    }
    preferences(&account, String::new()).await
}

#[tauri::command]
pub async fn set_autostart(state: State<'_, AppState>, enabled: bool) -> Response {
    let account = state.account.lock().await;
    require_user(&account)?;
    blocking(move || {
        autostart::set_enabled(enabled).map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                "已有其他启动项，未覆盖原配置"
            } else {
                "无法修改开机启动，请检查登录项权限"
            }
        })
    })
    .await?;
    preferences(&account, String::new()).await
}

#[tauri::command]
pub async fn save_atlas(state: State<'_, AppState>, address: String) -> Response {
    let account = state.account.lock().await;
    require_user(&account)?;
    if state.probing.load(Ordering::Acquire)
        || state
            .service
            .lock()
            .map_err(|_| "无法读取服务状态")?
            .active()
    {
        return Err("请先停止浏览器接入并等待检测完成，再修改 Atlas 地址".into());
    }
    spawn_blocking(move || desktop::save_atlas(&address))
        .await
        .map_err(|_| "无法写入 Atlas 配置")??;
    if let Some((_, session)) = account.as_ref() {
        session.reset_directory().await;
    }
    preferences(&account, String::new()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_identity_cannot_be_reused_for_another_account() {
        assert!(check_name("alice", " alice ").is_ok());
        assert!(check_name("alice", "bob").is_err());
        assert!(check_name("alice", "").is_err());
        assert!(require_user(&None).is_err());
    }

    #[test]
    fn preferences_never_serialize_passwords() {
        let public = Preferences {
            username: "user".into(),
            remember: true,
            has_saved: true,
            automatic: false,
            autostart: false,
            atlas_address: String::new(),
            warning: String::new(),
            logged_in: false,
        };
        let serialized = serde_json::to_value(public).unwrap();
        assert!(serialized.get("password").is_none());
        assert_eq!(serialized["hasSaved"], true);
        assert_eq!(serialized["loggedIn"], false);
    }
}
