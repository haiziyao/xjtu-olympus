use super::Result;
use charon_core::{
    WebZone, WebZones,
    atlas::{AtlasClient, Endpoint, Snapshot},
};
use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

pub const SUFFIX: &str = "hub.xjtu.cn";

pub struct Routes {
    pub names: Vec<(Endpoint, String)>,
    snapshot: Arc<Snapshot>,
    zones: Arc<WebZones>,
    expires: Instant,
}

impl Routes {
    fn build(snapshot: Arc<Snapshot>, ip: Ipv4Addr) -> Result<Self> {
        let mut names = Vec::new();
        let mut live = Vec::new();
        for (service, endpoints) in &snapshot.services {
            for &ep in endpoints {
                if matches!(ep.addr.ip(),std::net::IpAddr::V4(addr) if addr.octets()[0]==10)
                    && ep.addr.port() != 0
                {
                    live.push(service.as_str());
                    names.push((ep, format!("{service}.{SUFFIX}")));
                }
            }
        }
        Ok(Self {
            names,
            zones: Arc::new(WebZones::new([WebZone::new(SUFFIX, ip, live)?])?),
            snapshot,
            expires: Instant::now() + MAX_STALE,
        })
    }

    pub fn resolve(&self, host: &str, now: Instant) -> Option<Endpoint> {
        if now >= self.expires {
            return None;
        }
        self.names
            .iter()
            .find(|(_, name)| name == host)
            .map(|(endpoint, _)| *endpoint)
    }
}

// Atlas TTL describes node heartbeat expiry; clients have their own schedule.
const PERIOD: Duration = Duration::from_secs(3 * 3600);
const MAX_STALE: Duration = Duration::from_secs(24 * 3600);
const COOLDOWN: Duration = Duration::from_secs(30);
const NEGATIVE_TTL: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(1800);

type MissFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
type Completion = oneshot::Sender<Result<(), String>>;
enum Trigger {
    Manual(Completion),
    Miss(String, Completion),
    Failure,
}

#[derive(Clone)]
pub struct Directory {
    current: watch::Receiver<Arc<Routes>>,
    offline: Arc<WebZones>,
    trigger: mpsc::Sender<Trigger>,
}

impl Directory {
    pub fn routes(&self) -> Arc<Routes> {
        self.current.borrow().clone()
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.routes().snapshot.clone()
    }

    pub fn hosts(&self) -> Vec<String> {
        let routes = self.routes();
        if Instant::now() >= routes.expires {
            return Vec::new();
        }
        let mut hosts: Vec<_> = routes.names.iter().map(|(_, host)| host.clone()).collect();
        hosts.dedup();
        hosts
    }

    pub fn zones(&self) -> Arc<WebZones> {
        let r = self.routes();
        if Instant::now() >= r.expires {
            self.offline.clone()
        } else {
            r.zones.clone()
        }
    }

    pub fn zones_at(&self, ip: Ipv4Addr) -> Arc<WebZones> {
        let routes = self.routes();
        if Instant::now() >= routes.expires {
            return self.offline.clone();
        }
        let names = routes
            .names
            .iter()
            .filter_map(|(_, host)| host.split_once('.').map(|(label, _)| label));
        WebZone::new(SUFFIX, ip, names)
            .and_then(|zone| WebZones::new([zone]))
            .map(Arc::new)
            .unwrap_or_else(|_| self.offline.clone())
    }

    pub async fn refresh(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.trigger
            .send(Trigger::Manual(tx))
            .await
            .map_err(|_| "目录已关闭")?;
        rx.await.map_err(|_| "目录刷新中断")?
    }

    pub fn report_failure(&self) {
        let _ = self.trigger.try_send(Trigger::Failure);
    }

    pub async fn refresh_if_missing(&self, host: &str) {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let Some((label, zone)) = host.split_once('.') else {
            return;
        };
        if zone != SUFFIX
            || WebZone::new(SUFFIX, Ipv4Addr::LOCALHOST, [label]).is_err()
            || self.routes().resolve(&host, Instant::now()).is_some()
        {
            return;
        }
        let (tx, rx) = oneshot::channel();
        if self.trigger.try_send(Trigger::Miss(host, tx)).is_ok() {
            let _ = rx.await;
        }
    }

    pub fn miss_handler(&self) -> impl Fn(String) -> MissFuture + Send + Sync + 'static + use<> {
        let dir = self.clone();
        move |host| {
            let dir = dir.clone();
            Box::pin(async move { dir.refresh_if_missing(&host).await })
        }
    }

    pub fn start(
        client: AtlasClient,
        snapshot: Snapshot,
        ip: Ipv4Addr,
    ) -> Result<(Self, Vec<String>)> {
        let initial = Arc::new(Routes::build(Arc::new(snapshot), ip)?);
        let (tx, current) = watch::channel(initial);
        let (trigger, rx) = mpsc::channel(128);
        let offline = Arc::new(WebZones::new([WebZone::new(
            SUFFIX,
            ip,
            Vec::<String>::new(),
        )?])?);
        tokio::spawn(run(client, ip, tx, rx));
        let dir = Self {
            current,
            offline,
            trigger,
        };
        let hosts = dir.hosts();
        Ok((dir, hosts))
    }
}

struct Schedule {
    due: Instant,
    automatic_after: Instant,
    retry: Duration,
    negatives: HashMap<String, Instant>,
}

impl Schedule {
    fn new(now: Instant) -> Self {
        Self {
            due: now + PERIOD,
            automatic_after: now,
            retry: COOLDOWN,
            negatives: HashMap::new(),
        }
    }
    fn complete(&mut self, now: Instant, success: bool) {
        if success {
            self.due = now + PERIOD;
            self.automatic_after = now + COOLDOWN;
            self.retry = COOLDOWN;
        } else {
            self.due = now + self.retry;
            self.automatic_after = self.due;
            self.retry = (self.retry * 2).min(MAX_RETRY);
        }
    }
}

// One owner per directory performs all remote I/O. Messages that arrive while
// a fetch is in progress share its result even if an earlier waiter cancelled.
async fn run(
    client: AtlasClient,
    ip: Ipv4Addr,
    tx: watch::Sender<Arc<Routes>>,
    mut rx: mpsc::Receiver<Trigger>,
) {
    let mut schedule = Schedule::new(Instant::now());
    loop {
        let mut batch = Vec::new();
        tokio::select! {
            biased;
            _=tx.closed()=>return,
            _=tokio::time::sleep_until(schedule.due.into())=>{},
            event=rx.recv()=>{
                let Some(event)=event else {return};
                let now=Instant::now();
                if let Trigger::Miss(host,_) = &event
                    && (tx.borrow().resolve(host,now).is_some() ||
                        schedule.negatives.get(host).is_some_and(|until|*until>now)) {continue}
                if !matches!(event, Trigger::Manual(_)) && now<schedule.automatic_after {continue}
                batch.push(event);
            }
        }
        let previous = tx.borrow().snapshot.clone();
        let outcome = tokio::select! {
            _=tx.closed()=>return,
            result=client.fetch(previous.etag.as_deref())=>result,
        };
        let next = outcome
            .map_err(|_| "Atlas 暂时不可用，保留本地路由")
            .and_then(|value| {
                let snapshot = value.map(Arc::new).unwrap_or(previous);
                Routes::build(snapshot, ip).map_err(|_| "Atlas 目录无效，保留本地路由")
            });
        let now = Instant::now();
        schedule.complete(now, next.is_ok());
        let result = next.map(|routes| {
            schedule
                .negatives
                .retain(|host, until| *until > now && routes.resolve(host, now).is_none());
            tx.send_replace(Arc::new(routes));
        });
        for _ in 0..rx.len() {
            if let Ok(event) = rx.try_recv() {
                batch.push(event);
            }
        }
        for event in batch {
            let done = match event {
                Trigger::Failure => continue,
                Trigger::Manual(done) => done,
                Trigger::Miss(host, done) => {
                    if result.is_ok() && tx.borrow().resolve(&host, now).is_none() {
                        schedule.negatives.insert(host, now + NEGATIVE_TTL);
                    }
                    done
                }
            };
            let _ = done.send(result.map_err(str::to_owned));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_live_campus_endpoints_are_published() {
        let mut snap = Snapshot {
            direct: false,
            ttl: 10,
            etag: None,
            services: Default::default(),
        };
        let ep = Endpoint {
            addr: "10.10.0.9:1234".parse().unwrap(),
            https: false,
        };
        snap.services.insert("chat".into(), vec![ep]);
        snap.services.insert("new-blog".into(), vec![ep]);
        let ip = Ipv4Addr::new(127, 0, 0, 2);
        let host = "chat.hub.xjtu.cn";
        let a = Routes::build(Arc::new(snap.clone()), ip).unwrap();
        assert_eq!(a.resolve(host, Instant::now()), Some(ep));
        assert_eq!(a.resolve(host, a.expires), None);
        assert_eq!(a.resolve("new-blog.hub.xjtu.cn", Instant::now()), Some(ep));
        snap.services.remove("new-blog");
        snap.services.get_mut("chat").unwrap()[0].addr = "127.0.0.1:443".parse().unwrap();
        let b = Routes::build(Arc::new(snap.clone()), ip).unwrap();
        assert!(b.names.is_empty());
        assert_eq!(b.zones.lookup(host), charon_core::Lookup::UnknownService);
    }

    #[test]
    fn client_schedule_is_independent_of_heartbeat_and_retries_are_bounded() {
        let start = Instant::now();
        let mut schedule = Schedule::new(start);
        assert_eq!(schedule.due - start, Duration::from_secs(10800));
        let mut now = schedule.due;
        for delay in [30, 60, 120, 240, 480, 960, 1800, 1800] {
            schedule.complete(now, false);
            assert_eq!(schedule.due - now, Duration::from_secs(delay));
            assert_eq!(schedule.automatic_after, schedule.due);
            now = schedule.due;
        }
        schedule.complete(now, true);
        assert_eq!(schedule.due - now, PERIOD);
        assert_eq!(schedule.retry, COOLDOWN);
        assert_eq!(schedule.automatic_after - now, COOLDOWN);
    }

    #[tokio::test]
    async fn misses_coalesce_refresh_then_manual_304_renews_and_failure_keeps_cache() {
        use axum::{
            Router,
            http::{HeaderMap, StatusCode},
            routing::get,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = AtlasClient::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "test",
        )
        .unwrap();
        let mock=Router::new().route("/api/v1/nodes",get(move |headers:HeaderMap| {
            let attempt=counter.fetch_add(1,Ordering::SeqCst);
            async move{
                tokio::time::sleep(Duration::from_millis(10)).await;
                let (status,body)=match attempt {
                    0=>(StatusCode::OK,r#"{"ttl":1,"nodes":[]}"#),
                    1=>(StatusCode::OK,r#"{"ttl":1,"nodes":[{"campus_ip":"10.1.2.3","services":[{"service_name":"music","healthy":true,"protocol":"http","port":9000}]}]}"#),
                    2 if headers["if-none-match"]=="v1"=>(StatusCode::NOT_MODIFIED,""),
                    _=>(StatusCode::SERVICE_UNAVAILABLE,""),
                };
                (status,[("etag",format!("v{attempt}"))],body)
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let first = client.fetch(None).await.unwrap().unwrap();
        let (dir, hosts) = Directory::start(client, first, Ipv4Addr::LOCALHOST).unwrap();
        assert!(hosts.is_empty());
        dir.refresh_if_missing("www.example.org").await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let host = "music.hub.xjtu.cn";
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..100 {
            let reader = dir.clone();
            tasks.spawn(async move {
                reader.refresh_if_missing(host).await;
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        assert_eq!(dir.hosts(), [host]);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let old = dir.routes();
        dir.report_failure();
        dir.refresh_if_missing("random.hub.xjtu.cn").await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        dir.refresh().await.unwrap();
        assert!(dir.routes().expires > old.expires);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let renewed = dir.routes();
        assert!(dir.refresh().await.is_err());
        assert!(Arc::ptr_eq(&dir.routes(), &renewed));
        assert_eq!(dir.hosts(), [host]);
        server.abort();
    }
}
