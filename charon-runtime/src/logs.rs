//! 记录已通过入口校验的请求。仅采集已知字段，不接收整个请求或底层错误文本。
use crate::archive::Archive;
use axum::{
    body::{Body, Bytes},
    http::{Method, StatusCode},
    response::Response,
};
use charon_core::atlas::Endpoint;
use http_body::{Body as HttpBody, Frame, SizeHint};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    env, io,
    net::SocketAddr,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    task::{Context, Poll},
    thread,
    time::Instant,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const CAPACITY: usize = 2000;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const BACKUPS: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Channel {
    Direct,
    WebVPN,
    Unresolved,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub started_utc: String,
    pub method: String,
    pub domain: String,
    pub path: String,
    pub listener: SocketAddr,
    pub channel: Channel,
    pub gateway: Option<String>,
    pub target: Option<SocketAddr>,
    pub scheme: Option<String>,
    pub status: Option<u16>,
    pub elapsed_ms: u64,
    pub response_bytes: u64,
    pub error: Option<String>,
}
#[derive(Default, Debug, Serialize)]
pub struct Overview {
    pub total: usize,
    pub direct: usize,
    pub webvpn: usize,
    pub unresolved: usize,
    pub failed: usize,
    pub archive_errors: u64,
}
#[derive(Default)]
pub struct Filter<'a> {
    pub domain: Option<&'a str>,
    pub channel: Option<Channel>,
    pub errors_only: bool,
}
enum Command {
    Write(Box<Entry>),
    Clear(mpsc::Sender<io::Result<()>>),
}
struct Writer {
    tx: Option<mpsc::SyncSender<Command>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
struct State {
    recent: Mutex<VecDeque<Entry>>,
    errors: Arc<AtomicU64>,
    writer: Option<Writer>,
    next: AtomicU64,
}
#[derive(Clone)]
pub struct Logs(Arc<State>);

pub fn default_dir() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let path = env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Logs/Charon"));
    #[cfg(windows)]
    let path = env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Charon/Logs"));
    #[cfg(not(any(target_os = "macos", windows)))]
    let path = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|s| PathBuf::from(s).join(".local/state")))
        .map(|base| base.join("charon/logs"));
    path.filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("找不到用户日志目录"))
}

/// 桌面端按写入顺序从新到旧读取最近 2000 条，不启动写入线程，不创建目录或更改权限。
pub fn read_disk(dir: PathBuf) -> io::Result<Vec<Entry>> {
    let Some(archive) = Archive::existing(dir, MAX_BYTES, BACKUPS)? else {
        return Ok(Vec::new());
    };
    Ok(archive
        .read_recent(CAPACITY)?
        .into_iter()
        .rev()
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect())
}

/// 只在用户明确清理时调用。不会清除其他进程内的缓存或仍在队列中的记录。
pub fn clear_disk(dir: PathBuf) -> io::Result<()> {
    if let Some(mut archive) = Archive::existing(dir, MAX_BYTES, BACKUPS)? {
        archive.clear()?;
    }
    Ok(())
}

impl Logs {
    pub fn memory() -> Self {
        Self(Arc::new(State {
            recent: Mutex::new(VecDeque::new()),
            errors: Arc::new(AtomicU64::new(0)),
            writer: None,
            next: AtomicU64::new(1),
        }))
    }
    /// 在单个运行时内共享此对象。文件 I/O 在专用线程中进行。
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        let mut archive = Archive::open(dir, MAX_BYTES, BACKUPS)?;
        let mut recent = VecDeque::new();
        let mut next = 1;
        for line in archive.read_recent(CAPACITY)? {
            if let Ok(item) = serde_json::from_str::<Entry>(&line) {
                next = next.max(item.id.saturating_add(1));
                recent.push_back(item);
            }
        }
        let (tx, rx) = mpsc::sync_channel(512);
        let errors = Arc::new(AtomicU64::new(0));
        let failures = errors.clone();
        let worker = thread::Builder::new()
            .name("charon-log".into())
            .spawn(move || {
                for command in rx {
                    match command {
                        Command::Write(entry) => {
                            if serde_json::to_string(&entry)
                                .map_err(io::Error::other)
                                .and_then(|line| archive.append(&line))
                                .is_err()
                            {
                                failures.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Command::Clear(done) => {
                            let _ = done.send(archive.clear());
                        }
                    }
                }
            })?;
        Ok(Self(Arc::new(State {
            recent: Mutex::new(recent),
            errors,
            writer: Some(Writer {
                tx: Some(tx),
                worker: Some(worker),
            }),
            next: AtomicU64::new(next),
        })))
    }

    fn record(&self, entry: Entry) {
        let mut rows = self.0.recent.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = self.0.writer.as_ref().and_then(|w| w.tx.as_ref())
            && tx
                .try_send(Command::Write(Box::new(entry.clone())))
                .is_err()
        {
            self.0.errors.fetch_add(1, Ordering::Relaxed);
        }
        if rows.len() == CAPACITY {
            rows.pop_front();
        }
        rows.push_back(entry);
    }
    pub fn overview(&self) -> Overview {
        let rows = self.0.recent.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Overview {
            total: rows.len(),
            archive_errors: self.0.errors.load(Ordering::Relaxed),
            ..Default::default()
        };
        for row in rows.iter() {
            match row.channel {
                Channel::Direct => out.direct += 1,
                Channel::WebVPN => out.webvpn += 1,
                Channel::Unresolved => out.unresolved += 1,
            }
            out.failed += usize::from(row.error.is_some());
        }
        out
    }
    pub fn query(&self, filter: Filter<'_>) -> Vec<Entry> {
        let rows = self.0.recent.lock().unwrap_or_else(|e| e.into_inner());
        rows.iter()
            .rev()
            .filter(|row| {
                filter
                    .domain
                    .is_none_or(|domain| row.domain.eq_ignore_ascii_case(domain))
                    && filter.channel.is_none_or(|channel| row.channel == channel)
                    && (!filter.errors_only || row.error.is_some())
            })
            .cloned()
            .collect()
    }
    pub fn detail(&self, id: u64) -> Option<Entry> {
        self.0
            .recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|row| row.id == id)
            .cloned()
    }
    /// 显式清理，调用方应在后台线程执行。同步等待先前的写入完成。
    pub fn clear(&self) -> io::Result<()> {
        let mut rows = self.0.recent.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = self.0.writer.as_ref().and_then(|w| w.tx.as_ref()) {
            let (done, rx) = mpsc::channel();
            tx.send(Command::Clear(done))
                .map_err(|_| io::Error::other("日志线程已停止"))?;
            rx.recv().map_err(io::Error::other)??;
        }
        rows.clear();
        self.0.errors.store(0, Ordering::Relaxed);
        Ok(())
    }
    pub fn begin(
        &self,
        listener: SocketAddr,
        domain: String,
        method: &Method,
        path: &str,
    ) -> Trace {
        let method = match *method {
            Method::GET
            | Method::HEAD
            | Method::PUT
            | Method::POST
            | Method::DELETE
            | Method::OPTIONS
            | Method::PATCH => method.as_str(),
            _ => "OTHER",
        };
        // 仅记录已知路由，屏蔽查询参数、动态标识以及未知路径中的凭据。
        let route = match path.split(['?', '#']).next().unwrap_or_default() {
            p @ ("/" | "/api/posts" | "/api/info" | "/api/messages" | "/health"
            | "/favicon.ico") => p,
            p if p.starts_with("/api/posts/") && p.ends_with("/like") => "/api/posts/:id/like",
            _ => "/…",
        };
        let row = Entry {
            id: self.0.next.fetch_add(1, Ordering::Relaxed),
            started_utc: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_default(),
            method: method.to_owned(),
            domain,
            path: route.to_owned(),
            listener,
            channel: Channel::Unresolved,
            gateway: None,
            target: None,
            scheme: None,
            status: None,
            elapsed_ms: 0,
            response_bytes: 0,
            error: None,
        };
        Trace {
            logs: self.clone(),
            start: Instant::now(),
            row: Some(row),
        }
    }
}

pub struct Trace {
    logs: Logs,
    start: Instant,
    row: Option<Entry>,
}
impl Trace {
    pub fn selected(&mut self, ep: Endpoint, direct: bool) {
        if let Some(row) = self.row.as_mut() {
            row.channel = if direct {
                Channel::Direct
            } else {
                Channel::WebVPN
            };
            row.gateway = (!direct).then(|| xjtu_login_core::endpoints::WEBVPN.to_owned());
            row.target = Some(ep.addr);
            row.scheme = Some(if ep.https { "https" } else { "http" }.to_owned());
        }
    }
    pub fn fail(mut self, status: StatusCode, reason: &'static str) -> StatusCode {
        if let Some(row) = self.row.as_mut() {
            row.status = Some(status.as_u16());
        }
        self.finish(Some(reason));
        status
    }
    pub fn response(mut self, r: Response) -> Response {
        let (parts, body) = r.into_parts();
        if let Some(row) = self.row.as_mut() {
            row.status = Some(parts.status.as_u16());
            if parts.status.is_client_error() || parts.status.is_server_error() {
                row.error = Some(
                    parts
                        .status
                        .canonical_reason()
                        .unwrap_or("上游 HTTP 错误")
                        .into(),
                );
            }
        }
        if body.is_end_stream() {
            self.finish(None);
            return Response::from_parts(parts, body);
        }
        Response::from_parts(parts, Body::new(Measured { body, trace: self }))
    }
    fn finish(&mut self, reason: Option<&str>) {
        if let Some(mut row) = self.row.take() {
            row.elapsed_ms = self.start.elapsed().as_millis() as u64;
            if let Some(reason) = reason {
                row.error = Some(reason.into());
            }
            self.logs.record(row);
        }
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        self.finish(Some("请求取消或连接中断"));
    }
}
struct Measured {
    body: Body,
    trace: Trace,
}
impl HttpBody for Measured {
    type Data = Bytes;
    type Error = axum::Error;
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        match &frame {
            Poll::Ready(Some(Ok(data))) => {
                if let Some(data) = data.data_ref()
                    && let Some(row) = self.trace.row.as_mut()
                {
                    row.response_bytes += data.len() as u64;
                }
                if self.body.is_end_stream() {
                    self.trace.finish(None);
                }
            }
            Poll::Ready(Some(Err(_))) => self.trace.finish(Some("响应流读取失败")),
            Poll::Ready(None) => self.trace.finish(None),
            Poll::Pending => {}
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn start(logs: &Logs) -> Trace {
        logs.begin(
            "127.0.0.2:443".parse().unwrap(),
            "welcome.hub.xjtu.cn".into(),
            &Method::GET,
            "/api/info?ticket=secret",
        )
    }
    fn endpoint() -> Endpoint {
        Endpoint {
            addr: "10.2.3.4:8000".parse().unwrap(),
            https: false,
        }
    }
    #[tokio::test]
    async fn stream_logged_once_and_secrets_omitted() {
        let logs = Logs::memory();
        let mut trace = start(&logs);
        trace.selected(endpoint(), false);
        let r = trace.response(Response::new(Body::from("secret")));
        assert_eq!(logs.overview().total, 0);
        let _ = axum::body::to_bytes(r.into_body(), 100).await.unwrap();
        let row = logs.detail(1).unwrap();
        assert_eq!(row.response_bytes, 6);
        assert_eq!(row.path, "/api/info");
        assert_eq!(row.target, Some(endpoint().addr));
        assert!(row.gateway.is_some());
        assert!(!serde_json::to_string(&row).unwrap().contains("secret"));
        assert_eq!(logs.overview().webvpn, 1);
        assert_eq!(logs.overview().failed, 0);
    }

    #[test]
    fn errors_cancellation_and_filters() {
        let logs = Logs::memory();
        let mut trace = start(&logs);
        trace.selected(endpoint(), true);
        trace.fail(StatusCode::GATEWAY_TIMEOUT, "等待上游响应超时");
        drop(start(&logs));
        let rows = logs.query(Filter {
            channel: Some(Channel::Direct),
            errors_only: true,
            domain: Some("WELCOME.hub.xjtu.cn"),
        });
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, Some(504));
        assert!(rows[0].gateway.is_none());
        assert_eq!(logs.overview().failed, 2);
        assert_eq!(logs.overview().unresolved, 1);
    }

    #[test]
    fn persistence_and_clear() {
        let path = env::temp_dir().join(format!(
            "charon-logs-{}-{}",
            std::process::id(),
            OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        {
            let logs = Logs::open(path.clone()).unwrap();
            start(&logs).fail(StatusCode::SERVICE_UNAVAILABLE, "离线");
        }
        {
            let logs = Logs::open(path.clone()).unwrap();
            assert_eq!(logs.overview().failed, 1);
            assert_eq!(logs.detail(1).unwrap().status, Some(503));
            logs.clear().unwrap();
        }
        assert_eq!(Logs::open(path.clone()).unwrap().overview().total, 0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn desktop_reads_without_side_effects_and_limits_rows() -> io::Result<()> {
        let path = env::temp_dir().join(format!(
            "charon-read-{}-{}",
            std::process::id(),
            OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        assert!(read_disk(path.clone())?.is_empty());
        clear_disk(path.clone())?;
        assert!(!path.exists());
        std::fs::create_dir(&path)?;
        let file = path.join("charon.jsonl");
        let other = path.join("keep.jsonl");
        std::fs::write(&other, "untouched")?;
        let trace = start(&Logs::memory());
        let mut row = trace.row.clone().unwrap();
        let mut text = String::new();
        for i in 0..=CAPACITY {
            row.id = i as u64;
            text.push_str(&serde_json::to_string(&row)?);
            text.push('\n');
        }
        text.push_str("{unfinished");
        std::fs::write(&file, &text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750))?;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))?;
        }
        let rows = read_disk(path.clone())?;
        assert_eq!(rows.len(), CAPACITY);
        assert_eq!(rows[0].id, CAPACITY as u64);
        assert_eq!(rows.last().unwrap().id, 1);
        assert_eq!(std::fs::read_to_string(&file)?, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o750);
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o640);
        }
        clear_disk(path.clone())?;
        assert!(read_disk(path.clone())?.is_empty());
        assert!(other.exists());
        std::fs::remove_dir_all(path)
    }
}
