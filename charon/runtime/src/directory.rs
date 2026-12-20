use super::Result;
use charon_core::{
    WebZone, WebZones,
    atlas::{AtlasClient, Endpoint, Snapshot},
};
use std::{
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub const SUFFIX: &str = "hub.xjtu.cn";

pub struct Routes {
    pub names: Vec<(Endpoint, String)>,
    pub direct: bool,
    zones: Arc<WebZones>,
    expires: Instant,
}

impl Routes {
    fn build(snapshot: &Snapshot, ip: Ipv4Addr) -> Result<Self> {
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
            direct: snapshot.direct,
            zones: Arc::new(WebZones::new([WebZone::new(SUFFIX, ip, live)?])?),
            expires: Instant::now() + Duration::from_secs(snapshot.ttl.clamp(1, 300)),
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

#[derive(Clone)]
pub struct Directory {
    current: watch::Receiver<Arc<Routes>>,
    offline: Arc<WebZones>,
}

impl Directory {
    pub fn routes(&self) -> Arc<Routes> {
        self.current.borrow().clone()
    }
    pub fn zones(&self) -> Arc<WebZones> {
        let r = self.routes();
        if Instant::now() >= r.expires {
            self.offline.clone()
        } else {
            r.zones.clone()
        }
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn zones_at(&self, ip: Ipv4Addr) -> Arc<WebZones> {
        let routes = self.routes();
        if Instant::now() >= routes.expires {
            return self.offline.clone();
        }
        let names = routes
            .names
            .iter()
            .filter_map(|(_, host)| host.split_once('.').map(|(name, _)| name));
        WebZone::new(SUFFIX, ip, names)
            .and_then(|zone| WebZones::new([zone]))
            .map(Arc::new)
            .unwrap_or_else(|_| self.offline.clone())
    }
    pub fn start(
        client: AtlasClient,
        mut snapshot: Snapshot,
        ip: Ipv4Addr,
    ) -> Result<(Self, Vec<String>)> {
        let initial = Routes::build(&snapshot, ip)?;
        // Only the startup probe needs this list. Refreshes use the whole new snapshot.
        let mut hosts: Vec<_> = initial.names.iter().map(|(_, host)| host.clone()).collect();
        hosts.dedup();
        if hosts.is_empty() {
            return Err("Atlas 没有可用的网页服务".into());
        }
        let (tx, current) = watch::channel(Arc::new(initial));
        let offline = Arc::new(WebZones::new([WebZone::new(
            SUFFIX,
            ip,
            Vec::<String>::new(),
        )?])?);
        tokio::spawn(async move {
            loop {
                let interval = Duration::from_millis(snapshot.ttl.clamp(1, 60) * 500);
                tokio::select! {_=tx.closed()=>return,_=tokio::time::sleep(interval)=>{}}
                match client.fetch(snapshot.etag.as_deref()).await {
                    Ok(Some(next)) => snapshot = next,
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("Atlas 刷新失败，旧目录仅保留至 TTL 到期：{err}");
                        continue;
                    }
                }
                if let Ok(next) = Routes::build(&snapshot, ip)
                    && tx.send(Arc::new(next)).is_err()
                {
                    return;
                }
            }
        });
        Ok((Self { current, offline }, hosts))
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
        let a = Routes::build(&snap, ip).unwrap();
        assert_eq!(a.resolve(host, Instant::now()), Some(ep));
        assert_eq!(a.resolve(host, a.expires), None);
        assert_eq!(a.resolve("new-blog.hub.xjtu.cn", Instant::now()), Some(ep));
        snap.services.remove("new-blog");
        snap.services.get_mut("chat").unwrap()[0].addr = "127.0.0.1:443".parse().unwrap();
        let b = Routes::build(&snap, ip).unwrap();
        assert!(b.names.is_empty());
        assert_eq!(b.zones.lookup(host), charon_core::Lookup::UnknownService);
    }
}
