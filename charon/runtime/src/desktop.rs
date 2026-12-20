//! 桌面端的短时探测仅占用一个动态回环端口，不注册系统代理、DNS 或证书。
use crate::{directory::Directory, logs::Logs, tls, traced_proxy};
use charon_core::{
    atlas::{AtlasClient, Snapshot},
    serve_https,
};
use reqwest::{Certificate, Client, redirect::Policy};
use std::{
    future::pending,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use xjtu_login_core::AccountContext;

pub const DEFAULT_ATLAS_URL: &str = "https://atlas.xjtu-launcher.cn";
#[path = "catalog.rs"]
mod catalog;
pub use catalog::{Catalog, Site, atlas_address, fetch_catalog, save_atlas};

pub(crate) async fn configured_client() -> Result<AtlasClient, String> {
    tokio::task::spawn_blocking(catalog::load_client)
        .await
        .map_err(|_| "读取 Atlas 设置失败")?
}

pub struct DesktopSession {
    pub(crate) ctx: AccountContext,
}

impl DesktopSession {
    pub async fn login(username: &str, password: String) -> Result<Self, String> {
        let ctx = crate::login(username, password).await.map_err(|err| {
            use xjtu_login_core::Error;
            match err.downcast_ref::<Error>() {
                Some(Error::CaptchaRequired) => "登录需要图形验证码",
                Some(Error::IdentityRequired) => "登录需要选择身份",
                Some(Error::MfaRequired) => "登录需要二次验证",
                Some(Error::Rejected) => "认证未通过，请核对账号和密码",
                Some(Error::Network(_) | Error::Transport) => "无法连接登录服务",
                _ => "登录未完成，请检查账号和网络",
            }
            .to_owned()
        })?;
        ctx.forget_password();
        Ok(Self { ctx })
    }

    pub async fn probe(&self, logs: Logs) -> Result<(), String> {
        let (_, result) = self.probe_catalog(logs).await?;
        result
    }

    /// Use one snapshot for the displayed services and the probe targets.
    pub async fn probe_catalog(&self, logs: Logs) -> Result<(Catalog, Result<(), String>), String> {
        let client = configured_client().await?;
        let snapshot = client
            .fetch(None)
            .await
            .map_err(|_| "获取 Atlas 服务目录失败")?
            .ok_or("Atlas 未返回服务目录")?;
        let catalog = catalog::summarize(&snapshot);
        let result = self.probe_snapshot(logs, client, snapshot).await;
        Ok((catalog, result))
    }

    async fn probe_snapshot(
        &self,
        logs: Logs,
        client: AtlasClient,
        snapshot: Snapshot,
    ) -> Result<(), String> {
        let (dir, hosts) = Directory::start(client, snapshot, Ipv4Addr::LOCALHOST)
            .map_err(|_| "Atlas 当前没有可用的网页服务")?;
        let (cfg, der) = tls(&hosts, None).map_err(|_| "生成临时证书失败")?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "无法绑定临时回环端口")?;
        let addr = listener.local_addr().map_err(|_| "无法读取临时回环地址")?;
        let proxy = traced_proxy(dir, self.ctx.clone(), addr, logs);
        // 探测完成或调用者取消时，直接丢弃监听器和关联的会话任务。
        tokio::select! {
            _ = serve_https(listener, proxy.router(), cfg, pending()) => Err("临时 HTTPS 服务已退出".into()),
            result = timeout(Duration::from_secs(110), check(&hosts, addr, &der)) =>
                result.map_err(|_| "服务探测超时，请查看请求日志")?,
        }
    }
}

/// An API can reject GET / or require login while remaining reachable.
pub fn reachable(status: u16) -> bool {
    matches!(status, 200..=399 | 401 | 403 | 404 | 405)
}

pub async fn check(hosts: &[String], addr: SocketAddr, der: &[u8]) -> Result<(), String> {
    let cert = Certificate::from_der(der).map_err(|_| "读取临时证书失败")?;
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .tls_built_in_root_certs(false)
        .add_root_certificate(cert)
        .timeout(Duration::from_secs(48));
    for host in hosts {
        builder = builder.resolve(host, addr);
    }
    let client = builder.build().map_err(|_| "创建本机探测客户端失败")?;
    if hosts.is_empty() {
        return Err("Atlas 当前没有可用的网页服务".into());
    }
    let mut failed = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut pending = hosts.iter();
    loop {
        while tasks.len() < 4 {
            let Some(host) = pending.next() else {
                break;
            };
            let host = host.clone();
            let client = client.clone();
            tasks.spawn(async move {
                let ok = read(&client, &format!("https://{host}:{}/", addr.port())).await;
                (host, ok)
            });
        }
        let Some(done) = tasks.join_next().await else {
            break;
        };
        let (host, ok) = done.map_err(|_| "探测任务异常退出")?;
        if !ok {
            failed.push(host);
        }
    }
    failed.sort();
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "以下服务下线或探测失败，请查看日志：{}",
            failed.join("、")
        ))
    }
}

async fn read(client: &Client, url: &str) -> bool {
    let Ok(mut response) = client.get(url).send().await else {
        return false;
    };
    let ok = reachable(response.status().as_u16());
    let mut bytes = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                bytes += chunk.len();
                if bytes > 8 * 1024 * 1024 {
                    return false;
                }
            }
            Ok(None) => return ok,
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn probes_new_services_at_root_without_requiring_site_specific_content() {
        let hosts = vec!["new-api.hub.xjtu.cn".into(), "other.hub.xjtu.cn".into()];
        let (cfg, der) = tls(&hosts, None).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/",
                axum::routing::get(|| async { axum::http::StatusCode::NO_CONTENT }),
            )
            .fallback(|| async { axum::http::StatusCode::BAD_GATEWAY });
        tokio::select! {
            _=serve_https(listener,app,cfg,pending())=>panic!("server stopped"),
            result=check(&hosts,addr,&der)=>result.unwrap()
        }
        assert!(reachable(404));
        assert!(!reachable(502));
    }

    #[test]
    fn desktop_session_can_be_shared() {
        fn shared<T: Send + Sync>() {}
        fn send<T: Send>(_: T) {}
        shared::<DesktopSession>();
        fn check(session: &DesktopSession) {
            send(session.probe(Logs::memory()));
        }
        let _ = check;
        send(DesktopSession::login("user", "test".into()));
    }
}
