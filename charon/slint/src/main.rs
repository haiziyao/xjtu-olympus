#![deny(unsafe_code)]
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[path = "../../shared/autostart.rs"]
mod autostart;
#[path = "../../shared/credentials.rs"]
mod credentials;
use credentials::Mode;

use charon_runtime::{
    DesktopSession,
    logs::{self, Channel, Entry, Logs},
};
use chrono::{DateTime, Local};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, mpsc},
    time::Duration,
};
slint::include_modules!();

fn channel(c: Channel) -> &'static str {
    match c {
        Channel::Direct => "直连",
        Channel::WebVPN => "WebVPN",
        Channel::Unresolved => "未选择",
    }
}

fn row(e: &Entry) -> Row {
    let t = DateTime::parse_from_rfc3339(&e.started_utc)
        .map(|d| d.with_timezone(&Local).format("%H:%M:%S").to_string())
        .unwrap_or_default();
    Row {
        id: e.id.to_string().into(),
        time: t.into(),
        domain: e.domain.as_str().into(),
        channel: channel(e.channel).into(),
        status: e
            .status
            .map_or_else(|| "—".to_string(), |s| s.to_string())
            .into(),
        elapsed: if e.elapsed_ms < 1000 {
            format!("{} ms", e.elapsed_ms)
        } else {
            format!("{:.2} s", e.elapsed_ms as f64 / 1000.)
        }
        .into(),
        method: e.method.as_str().into(),
        path: e.path.as_str().into(),
        target: e
            .target
            .map_or_else(|| "未选择目标".to_string(), |a| a.to_string())
            .into(),
        listener: e.listener.to_string().into(),
        gateway: e
            .gateway
            .as_deref()
            .unwrap_or_default()
            .trim_start_matches("https://")
            .into(),
        error: e.error.as_deref().unwrap_or_default().into(),
        size: format!("{} B", e.response_bytes).into(),
    }
}

#[derive(Default)]
struct Table {
    data: Vec<Entry>,
    shown: Vec<usize>,
    term: String,
    kind: String,
}
impl Table {
    fn matches(&self, e: &Entry) -> bool {
        let valid = match self.kind.as_str() {
            "错误" => e.error.is_some(),
            "WebVPN" | "直连" => channel(e.channel) == self.kind,
            _ => true,
        };
        valid
            && (self.term.is_empty()
                || e.domain.contains(&self.term)
                || e.path.to_lowercase().contains(&self.term)
                || e.target.is_some_and(|a| a.to_string().contains(&self.term))
                || e.listener.to_string().contains(&self.term))
    }
    fn get(&self, i: i32) -> Option<&Entry> {
        self.data.get(*self.shown.get(usize::try_from(i).ok()?)?)
    }
    fn render(&mut self, win: &Dashboard) {
        self.shown = self
            .data
            .iter()
            .enumerate()
            .filter_map(|(i, e)| self.matches(e).then_some(i))
            .collect();
        let rows = self
            .shown
            .iter()
            .map(|i| row(&self.data[*i]))
            .collect::<Vec<_>>();
        let count = |ch| self.data.iter().filter(|e| e.channel == ch).count();
        win.set_summary(
            format!(
                "共 {} 条    ·    失败 {} 条",
                self.data.len(),
                self.data.iter().filter(|e| e.error.is_some()).count()
            )
            .into(),
        );
        win.set_channels(
            format!(
                "直连 {} 次    ·    WebVPN {} 次    ·    未选择 {} 次",
                count(Channel::Direct),
                count(Channel::WebVPN),
                count(Channel::Unresolved)
            )
            .into(),
        );
        win.set_rows(ModelRc::new(VecModel::from(rows)));
        win.set_selected(0);
    }
}

fn notice(win: &Dashboard, text: &str) {
    win.set_notice(text.into());
    let weak = win.as_weak();
    let text = text.to_owned();
    Timer::single_shot(Duration::from_secs(4), move || {
        if let Some(win) = weak.upgrade()
            && win.get_notice() == text.as_str()
        {
            win.set_notice(SharedString::default());
        }
    });
}

fn export(dir: &Path, rows: &[Entry]) -> io::Result<PathBuf> {
    let sub = dir.join("Exports");
    fs::create_dir_all(&sub)?;
    let path = sub.join(format!(
        "Charon-{}.jsonl",
        Local::now().format("%Y%m%d-%H%M%S-%3f")
    ));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    for entry in rows {
        serde_json::to_writer(&mut file, entry)?;
        writeln!(file)?;
    }
    file.sync_all()?;
    Ok(path)
}
fn reveal(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let command = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    std::process::Command::new(command).arg(dir).spawn()?;
    Ok(())
}

async fn authenticate(name: &str, secret: String) -> Result<DesktopSession, String> {
    tokio::time::timeout(Duration::from_secs(60), DesktopSession::login(name, secret))
        .await
        .unwrap_or_else(|_| Err("登录超时，请检查网络".into()))
}

enum Event {
    Start(Result<bool, &'static str>),
    Saved(Result<(), String>),
    Prefill(String, zeroize::Zeroizing<String>),
    Forgotten(Result<(), &'static str>),
    Warning(&'static str),
    Login(String, Result<DesktopSession, String>),
    Read(u64, io::Result<Vec<Entry>>),
    Probed(u64, Result<(), String>),
}
fn sync_credentials(win: &Dashboard) {
    let mode = credentials::mode();
    win.set_auto_login(mode == Mode::Automatic);
    win.set_remembered(matches!(mode, Mode::Remember | Mode::Automatic));
    win.set_pending_auto(false);
}

fn probe(
    win: &Dashboard,
    session: Arc<DesktopSession>,
    logs: Logs,
    run: u64,
    tx: mpsc::Sender<Event>,
) -> tokio::task::JoinHandle<()> {
    win.set_busy(true);
    win.set_status("检测服务中".into());
    tokio::spawn(async move {
        let _ = tx.send(Event::Probed(run, session.probe(logs).await));
    })
}

fn sample() -> Vec<Entry> {
    [
        ("welcome", "/api/info", false, 200, 126),
        ("chat", "/api/messages", true, 200, 8),
        ("openlife", "/api/posts", false, 502, 3210),
        ("chat", "/", true, 200, 12),
        ("welcome", "/", false, 200, 118),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, path, direct, status, elapsed))| Entry {
        id: 5 - i as u64,
        started_utc: format!(
            "2026-01-01T13:{:02}:{:02}Z",
            if i == 0 { 40 } else { 39 },
            [6, 52, 28, 19, 2][i]
        ),
        method: "GET".into(),
        domain: format!("{name}.hub.xjtu.cn"),
        path: path.into(),
        listener: "127.0.0.2:443".parse().unwrap(),
        channel: if direct {
            Channel::Direct
        } else {
            Channel::WebVPN
        },
        gateway: (!direct).then(|| "https://webvpn.xjtu.edu.cn".into()),
        target: Some(
            format!(
                "10.12.4.8:{}",
                match name {
                    "chat" => 8081,
                    "openlife" => 8082,
                    _ => 8080,
                }
            )
            .parse()
            .unwrap(),
        ),
        scheme: Some("http".into()),
        status: Some(status),
        elapsed_ms: elapsed,
        response_bytes: if status == 200 { 1296 } else { 0 },
        error: (status == 502).then(|| "连接上游或发送请求失败".into()),
    })
    .collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let _guard = rt.enter();
    let login = LoginWindow::new()?;
    let dash = Dashboard::new()?;
    let preview = std::env::args().nth(1).as_deref() == Some("--preview");
    let table = Rc::new(RefCell::new(Table::default()));
    let dir = logs::default_dir()?;
    dash.set_folder(dir.to_string_lossy().as_ref().into());
    dash.set_system(
        format!(
            "{}  ·  {}  ·  Charon {}",
            match std::env::consts::OS {
                "macos" => "macOS",
                "linux" => "Linux",
                "windows" => "Windows",
                name => name,
            },
            std::env::consts::ARCH,
            env!("CARGO_PKG_VERSION")
        )
        .into(),
    );
    let (tx, rx) = mpsc::channel();
    dash.set_atlas_address(charon_runtime::DEFAULT_ATLAS_URL.into());

    let startup = std::env::args().nth(1).as_deref() == Some("--autostart");
    let mode = if preview {
        Mode::First
    } else {
        credentials::mode()
    };
    let automatic = mode == Mode::Automatic;
    login.set_remember(mode != Mode::Off);
    if !preview {
        sync_credentials(&dash);
    }
    if !preview {
        dash.set_saving_settings(true);
        let tx = tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Event::Start(
                autostart::enabled().map_err(|_| "无法读取开机自启动状态"),
            ));
        });
    }
    {
        let weak = dash.as_weak();
        dash.on_minimize(move || {
            if let Some(win) = weak.upgrade() {
                win.window().set_minimized(true)
            }
        });
    }
    {
        let weak = dash.as_weak();
        let tx = tx.clone();
        dash.on_toggle_autostart(move || {
            let Some(win) = weak.upgrade() else { return };
            if win.get_preview() || win.get_saving_settings() {
                return;
            }
            win.set_saving_settings(true);
            let enable = !win.get_autostart();
            let tx = tx.clone();
            tokio::task::spawn_blocking(move || {
                let result = autostart::set_enabled(enable)
                    .and_then(|_| autostart::enabled())
                    .map_err(|_| "无法修改开机自启动，请检查登录项权限");
                let _ = tx.send(Event::Start(result));
            });
        });
    }
    {
        let weak = dash.as_weak();
        let tx = tx.clone();
        dash.on_toggle_auto_login(move || {
            let Some(win) = weak.upgrade() else { return };
            if win.get_preview() || win.get_saving_settings() {
                return;
            }
            if !win.get_remembered() {
                win.set_pending_auto(!win.get_pending_auto());
                if win.get_pending_auto() {
                    notice(&win, "请在下方填写密码并保存，即可开启自动登录");
                }
                return;
            }
            let enabled = !win.get_auto_login();
            let tx = tx.clone();
            win.set_saving_settings(true);
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(Event::Saved(
                    credentials::automatic(enabled).map_err(str::to_owned),
                ));
            });
        });
    }
    {
        let weak = dash.as_weak();
        let signin = login.as_weak();
        let tx = tx.clone();
        dash.on_save_credentials(move || {
            let (Some(win), Some(login)) = (weak.upgrade(), signin.upgrade()) else {
                return;
            };
            if win.get_preview() || win.get_saving_settings() {
                return;
            }
            let name = win.get_saved_name().trim().to_owned();
            if name != login.get_username().trim() || win.get_saved_password().is_empty() {
                notice(&win, "请填写当前登录账号及密码");
                return;
            }
            let auto = win.get_auto_login() || win.get_pending_auto();
            let secret = zeroize::Zeroizing::new(win.get_saved_password().to_string());
            win.set_saved_password("".into());
            win.set_saving_settings(true);
            let tx = tx.clone();
            tokio::spawn(async move {
                let result = match authenticate(&name, secret.to_string()).await {
                    Ok(_) => {
                        tokio::task::spawn_blocking(move || credentials::save(&name, &secret, auto))
                            .await
                            .unwrap_or(Err("无法保存凭据"))
                            .map_err(str::to_owned)
                    }
                    Err(e) => Err(e),
                };
                let _ = tx.send(Event::Saved(result));
            });
        });
    }
    let state = Rc::new(RefCell::new(Session::default()));
    {
        let tx = tx.clone();
        let weak = login.as_weak();
        login.on_login(move |username, password| {
            let Some(win) = weak.upgrade() else { return };
            if win.get_busy() {
                return;
            }
            if username.trim().is_empty() || password.is_empty() {
                win.set_message("请输入学号 / 工号和密码".into());
                return;
            }
            win.set_message("".into());
            win.set_busy(true);
            let name = username.trim().to_owned();
            let remember = win.get_remember();
            let secret = zeroize::Zeroizing::new(password.to_string());
            win.set_password("".into());
            let tx = tx.clone();
            tokio::spawn(async move {
                let res = authenticate(&name, secret.to_string()).await;
                let mut warning = None;
                if res.is_ok() {
                    let user = name.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        if remember {
                            credentials::save(&user, &secret, false)
                        } else {
                            credentials::forget(false)
                        }
                    })
                    .await
                    .unwrap_or(Err("无法更新登录凭据"));
                    warning = result.err();
                }
                let _ = tx.send(Event::Login(name, res));
                if let Some(msg) = warning {
                    let _ = tx.send(Event::Warning(msg));
                }
            });
        });
    }
    {
        let weak = dash.as_weak();
        let table = table.clone();
        dash.on_filter(move |term, kind| {
            if let Some(win) = weak.upgrade() {
                let mut t = table.borrow_mut();
                t.term = term.trim().to_lowercase();
                t.kind = kind.to_string();
                t.render(&win);
            }
        });
    }
    {
        let weak = dash.as_weak();
        let table = table.clone();
        dash.on_copy(move |i| {
            if let Some(win) = weak.upgrade()
                && let Some(e) = table.borrow().get(i)
            {
                let copied = serde_json::to_string_pretty(e).ok().is_some_and(|s| {
                    arboard::Clipboard::new()
                        .and_then(|mut c| c.set_text(s))
                        .is_ok()
                });
                notice(
                    &win,
                    if copied {
                        "已复制请求详情"
                    } else {
                        "无法访问剪贴板"
                    },
                );
            }
        });
    }
    {
        let weak = dash.as_weak();
        let table = table.clone();
        let dir = dir.clone();
        dash.on_export_logs(move || {
            if let Some(win) = weak.upgrade() {
                if win.get_preview() {
                    notice(&win, "示例数据不会导出");
                    return;
                }
                if table.borrow().data.is_empty() {
                    notice(&win, "暂无可导出的日志");
                    return;
                }
                match export(&dir, &table.borrow().data) {
                    Ok(_) => {
                        notice(&win, "已导出至日志目录的 Exports 文件夹");
                        let _ = reveal(&dir.join("Exports"));
                    }
                    Err(_) => notice(&win, "无法写入导出文件"),
                }
            }
        });
    }
    {
        let weak = dash.as_weak();
        let dir = dir.clone();
        dash.on_reveal(move || {
            if let Some(win) = weak.upgrade()
                && reveal(&dir).is_err()
            {
                notice(&win, "无法打开日志目录")
            }
        });
    }
    {
        let weak = dash.as_weak();
        let table = table.clone();
        let state = state.clone();
        let dir = dir.clone();
        dash.on_clear_logs(move || {
            if let Some(win) = weak.upgrade() {
                if win.get_preview() {
                    notice(&win, "演示模式不会清理真实日志");
                    return;
                }
                let mut s = state.borrow_mut();
                if win.get_busy() {
                    notice(&win, "请在检测完成后清理");
                    return;
                }
                if s.memory.clear().is_err() || logs::clear_disk(dir.clone()).is_err() {
                    notice(&win, "清理失败，请检查目录权限");
                    return;
                }
                s.run += 1;
                s.loading = false;
                let mut t = table.borrow_mut();
                t.data.clear();
                t.render(&win);
                notice(&win, "已清空请求日志");
            }
        });
    }
    {
        let weak = dash.as_weak();
        let state = state.clone();
        let tx = tx.clone();
        dash.on_probe(move || {
            if let Some(win) = weak.upgrade() {
                let mut s = state.borrow_mut();
                if let Some(session) = s.session.clone() {
                    if !win.get_busy() {
                        s.job = Some(probe(&win, session, s.memory.clone(), s.run, tx.clone()));
                    }
                } else {
                    notice(&win, "请先登录以检测真实服务");
                }
            }
        });
    }
    {
        let weak = dash.as_weak();
        let signin = login.as_weak();
        let state = state.clone();
        let table = table.clone();
        let tx = tx.clone();
        dash.on_logout(move || {
            if let (Some(win), Some(form)) = (weak.upgrade(), signin.upgrade()) {
                let mut s = state.borrow_mut();
                if win.get_saving_settings() {
                    notice(&win, "请先完成或取消设置");
                    return;
                }
                if win.get_remembered() && !win.get_preview() {
                    win.set_saving_settings(true);
                    let tx = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = tx.send(Event::Forgotten(credentials::forget(true)));
                    });
                    return;
                }
                if let Some(job) = s.job.take() {
                    job.abort();
                }
                *s = Session {
                    run: s.run + 1,
                    ..Default::default()
                };
                let mut t = table.borrow_mut();
                t.data.clear();
                t.render(&win);
                win.set_notice("".into());
                win.set_busy(false);
                win.set_preview(false);
                form.set_password("".into());
                win.set_saved_name("".into());
                win.set_saved_password("".into());
                win.set_pending_auto(false);
                form.set_username("".into());
                form.set_message("".into());
                let _ = form.show();
                let _ = win.hide();
            }
        });
    }
    {
        let weak = dash.as_weak();

        dash.window().on_close_requested(move || {
            if let Some(win) = weak.upgrade()
                && win.get_saving_settings()
            {
                notice(&win, "请先完成或取消设置");
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    let mut minimize_after_login = startup && automatic;
    if matches!(mode, Mode::Remember | Mode::Automatic) {
        login.set_busy(true);
        if automatic {
            login.set_message("正在自动登录…".into());
        }
        let tx = tx.clone();
        tokio::spawn(async move {
            let (name, mut result) = match tokio::task::spawn_blocking(credentials::load).await {
                Ok(Ok((name, password))) if !automatic => {
                    let _ = tx.send(Event::Prefill(name, zeroize::Zeroizing::new(password)));
                    return;
                }
                Ok(Ok((name, password))) => {
                    let result = authenticate(&name, password).await;
                    (name, result)
                }
                _ => (String::new(), Err("无法读取系统凭据，请手动登录".into())),
            };
            if automatic && let Err(msg) = &mut result {
                match credentials::automatic(false) {
                    Ok(()) => msg.push_str("。已关闭自动登录"),
                    Err(error) => *msg = error.into(),
                }
            }
            let _ = tx.send(Event::Login(name, result));
        });
    }
    let timer = Timer::default();
    let mut last = std::time::Instant::now() - Duration::from_secs(5);
    let form = login.as_weak();
    let home = dash.as_weak();
    let view = table.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(140), move || {
        let (Some(win), Some(login)) = (home.upgrade(), form.upgrade()) else {
            return;
        };
        let mut s = state.borrow_mut();
        for event in rx.try_iter() {
            match event {
                Event::Start(result) => {
                    win.set_saving_settings(false);
                    match result {
                        Ok(v) => win.set_autostart(v),
                        Err(msg) => notice(&win, msg),
                    }
                }
                Event::Prefill(name, secret) => {
                    login.set_username(name.into());
                    login.set_password(secret.as_str().into());
                    login.set_busy(false);
                }
                Event::Warning(msg) => notice(&win, msg),
                Event::Saved(result) => {
                    win.set_saving_settings(false);
                    match result {
                        Ok(()) => {
                            sync_credentials(&win);
                            login.set_remember(true);
                            win.set_saved_name(login.get_username());
                            notice(
                                &win,
                                if win.get_auto_login() {
                                    "凭据已保存，自动登录已开启"
                                } else {
                                    "凭据已保存，自动登录已关闭"
                                },
                            );
                        }
                        Err(msg) => notice(&win, &msg),
                    }
                }
                Event::Forgotten(result) => {
                    win.set_saving_settings(false);
                    sync_credentials(&win);
                    if win.get_remembered() {
                        notice(&win, "无法清除已保存的凭据，请检查配置目录权限");
                    } else {
                        let weak = win.as_weak();
                        let signin = login.as_weak();
                        Timer::single_shot(Duration::ZERO, move || {
                            if let Some(win) = weak.upgrade() {
                                win.invoke_logout();
                            }
                            if let (Some(form), Err(msg)) = (signin.upgrade(), result) {
                                form.set_message(msg.into());
                            }
                        });
                    }
                }
                Event::Login(name, result) => {
                    win.set_saved_name(name.as_str().into());
                    login.set_username(name.into());
                    sync_credentials(&win);
                    login.set_busy(false);
                    match result {
                        Err(msg) => {
                            minimize_after_login = false;

                            login.set_message(msg.into());
                        }
                        Ok(session) => {
                            let session = Arc::new(session);
                            s.session = Some(session.clone());
                            s.memory = Logs::open(dir.join("Checks")).unwrap_or_else(|_| {
                                notice(&win, "检测日志无法写入磁盘，本次仅保存在内存");
                                Logs::memory()
                            });
                            s.run += 1;
                            win.set_page(1);
                            win.set_preview(false);
                            let _ = win.show();
                            if minimize_after_login {
                                win.window().set_minimized(true);
                                minimize_after_login = false;
                            }
                            let _ = login.hide();
                            s.job = Some(probe(&win, session, s.memory.clone(), s.run, tx.clone()));
                            last = std::time::Instant::now() - Duration::from_secs(5);
                        }
                    }
                }
                Event::Probed(run, result) if run == s.run => {
                    win.set_status("已登录".into());
                    win.set_busy(false);
                    notice(
                        &win,
                        result
                            .as_ref()
                            .err()
                            .map(String::as_str)
                            .unwrap_or("三个服务检测完成"),
                    );
                    last = std::time::Instant::now() - Duration::from_secs(5);
                    s.force = true;
                }
                Event::Read(run, result) if run == s.run => {
                    s.loading = false;
                    let mut data = s.memory.query(Default::default());
                    if let Ok(mut disk) = result {
                        data.append(&mut disk)
                    } else {
                        notice(&win, "读取历史日志失败");
                    }
                    data.sort_by(|a, b| b.started_utc.cmp(&a.started_utc));
                    data.truncate(2000);
                    let mut t = view.borrow_mut();
                    if data.len() != t.data.len()
                        || data.first().map(|e| &e.started_utc)
                            != t.data.first().map(|e| &e.started_utc)
                    {
                        let selected = t.get(win.get_selected()).map(|e| e.started_utc.clone());
                        t.data = data;
                        t.render(&win);
                        if let Some(ts) = selected
                            && let Some(idx) =
                                t.shown.iter().position(|i| t.data[*i].started_utc == ts)
                        {
                            win.set_selected(idx as i32);
                        }
                    }
                }
                _ => {}
            }
        }
        if s.session.is_some()
            && !s.loading
            && (s.force || (win.get_auto_refresh() && last.elapsed() >= Duration::from_secs(2)))
        {
            last = std::time::Instant::now();
            s.loading = true;
            s.force = false;
            let run = s.run;
            let tx = tx.clone();
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(Event::Read(run, logs::read_disk(dir)));
            });
        }
    });
    if preview {
        dash.set_preview(true);
        if let Some(page) = std::env::args().nth(2).and_then(|v| v.parse::<i32>().ok()) {
            dash.set_page(page.clamp(0, 3));
        }
        dash.set_status("演示数据".into());
        let mut t = table.borrow_mut();
        t.data = sample();
        t.render(&dash);
        dash.show()?;
    } else {
        login.show()?;
    }
    slint::run_event_loop()?;
    Ok(())
}
struct Session {
    run: u64,
    session: Option<Arc<DesktopSession>>,
    memory: Logs,
    job: Option<tokio::task::JoinHandle<()>>,
    loading: bool,
    force: bool,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            run: 0,
            session: None,
            memory: Logs::memory(),
            job: None,
            loading: false,
            force: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_and_detail_use_same_index() {
        let mut t = Table {
            data: sample(),
            kind: "错误".into(),
            term: "10.12.4.8".into(),
            ..Default::default()
        };
        t.shown = t
            .data
            .iter()
            .enumerate()
            .filter_map(|(i, e)| t.matches(e).then_some(i))
            .collect();
        assert_eq!(t.shown.len(), 1);
        assert_eq!(row(t.get(0).unwrap()).status, "502");
        assert!(t.get(-1).is_none());
        t.kind = "直连".into();
        t.term = "chat".into();
        assert_eq!(t.data.iter().filter(|e| t.matches(e)).count(), 2);
        t.term = "/api/messages".into();
        assert_eq!(t.data.iter().filter(|e| t.matches(e)).count(), 1);
    }
    #[test]
    fn export_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "charon-export-{}-{}",
            std::process::id(),
            Local::now().timestamp_micros()
        ));
        let out = export(&dir, &sample()).unwrap();
        let text = fs::read_to_string(out).unwrap();
        assert_eq!(text.lines().count(), 5);
        for line in text.lines() {
            serde_json::from_str::<Entry>(line).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
