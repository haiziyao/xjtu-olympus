use super::{Result, SERVICES};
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
    fn build(snapshot: &Snapshot, ip: Ipv4Addr, approved: &[&str]) -> Result<Self> {
        let mut names = Vec::new();
        let mut live = Vec::new();
        for &service in approved {
            if let Some(endpoints) = snapshot.services.get(service) {
                for &ep in endpoints {
                    if matches!(ep.addr.ip(),std::net::IpAddr::V4(addr) if addr.octets()[0]==10)
                        && ep.addr.port() != 0
                    {
                        live.push(service);
                        names.push((ep, format!("{service}.{SUFFIX}")));
                    }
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
    #[cfg(target_os="macos")]
    pub(crate) fn zones_at(&self, ip: Ipv4Addr)->Arc<WebZones> {
        let routes=self.routes();
        let names=SERVICES.into_iter().filter(|name|routes.resolve(&format!("{name}.{SUFFIX}"),Instant::now()).is_some());
        WebZone::new(SUFFIX,ip,names).and_then(|zone|WebZones::new([zone])).map(Arc::new).unwrap_or_else(|_|self.offline.clone())
    }
    pub fn start(
        client: AtlasClient,
        mut snapshot: Snapshot,
        ip: Ipv4Addr,
    ) -> Result<(Self, Vec<String>)> {
        let initial = Routes::build(&snapshot, ip, &SERVICES)?;
        // Certificate and proxy exclusions are fixed for this authorized session.
        let approved: Vec<_> = SERVICES
            .into_iter()
            .filter(|s| {
                initial
                    .resolve(&format!("{s}.{SUFFIX}"), Instant::now())
                    .is_some()
            })
            .collect();
        if approved.is_empty() {
            return Err("Atlas 没有可用的受支持网页".into());
        }
        let hosts = approved.iter().map(|s| format!("{s}.{SUFFIX}")).collect();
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
                if let Ok(next) = Routes::build(&snapshot, ip, &approved)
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
    fn only_approved_live_endpoints_are_published() {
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
        snap.services.insert("welcome".into(), vec![ep]);
        let ip = Ipv4Addr::new(127, 0, 0, 2);
        let host = "chat.hub.xjtu.cn";
        let a = Routes::build(&snap, ip, &["chat"]).unwrap();
        assert_eq!(a.resolve(host, Instant::now()), Some(ep));
        assert_eq!(a.resolve(host, a.expires), None);
        assert_eq!(a.resolve("welcome.hub.xjtu.cn", Instant::now()), None);
        snap.services.get_mut("chat").unwrap()[0].addr = "127.0.0.1:443".parse().unwrap();
        let b = Routes::build(&snap, ip, &["chat"]).unwrap();
        assert!(b.names.is_empty());
        assert_eq!(b.zones.lookup(host), charon_core::Lookup::UnknownService);
    }
}
