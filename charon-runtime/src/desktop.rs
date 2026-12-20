//! 桌面端的短时探测仅占用一个动态回环端口，不注册系统代理、DNS 或证书。
use crate::{
    directory::{Directory, SUFFIX},
    logs::Logs,
    tls, traced_proxy,
};
use charon_core::{atlas::AtlasClient, serve_https};
use reqwest::{Certificate, Client, redirect::Policy};
use std::{
    future::pending,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{net::TcpListener, time::timeout};
use xjtu_login_core::AccountContext;
use zeroize::Zeroizing;

pub const DEFAULT_ATLAS_URL: &str = "https://atlas.xjtu-launcher.cn";
fn default_atlas_url() -> String {
    DEFAULT_ATLAS_URL.to_owned()
}

// 不反序列化命令行配置中的账号密码。
#[derive(serde::Deserialize, serde::Serialize)]
struct Discovery {
    #[serde(default = "default_atlas_url")]
    atlas_url: String,
    group: String,
    dns_zone: String,
    atlas_secret: String,
}

fn atlas(raw: &str) -> Result<AtlasClient, String> {
    let config: Discovery = toml::from_str(raw).map_err(|_| "Atlas 配置格式不正确")?;
    let secret = Zeroizing::new(config.atlas_secret);
    if config.atlas_url.trim_end_matches('/') != DEFAULT_ATLAS_URL
        || config.group != "prod"
        || config.dns_zone != SUFFIX
    {
        return Err("请核对 Atlas 生产地址、分组和私有域".into());
    }
    AtlasClient::new(&config.atlas_url, &config.group, &secret)
        .map_err(|_| "Atlas 客户端初始化失败".into())
}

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
        let client = configured_client().await?;
        let snapshot = client
            .fetch(None)
            .await
            .map_err(|_| "获取 Atlas 服务目录失败")?
            .ok_or("Atlas 未返回服务目录")?;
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

async fn check(hosts: &[String], addr: SocketAddr, der: &[u8]) -> Result<(), String> {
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
    let mut failed = Vec::new();
    for (service, api) in [
        ("welcome", "/api/info"),
        ("chat", "/api/messages"),
        ("openlife", "/api/posts"),
    ] {
        let host = format!("{service}.{SUFFIX}");
        if !hosts.contains(&host) {
            failed.push(service);
            continue;
        }
        let base = format!("https://{host}:{}", addr.port());
        let home = read(&client, &base, "/").await;
        let data = read(&client, &base, api).await;
        if !home || !data {
            failed.push(service);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "以下服务下线或探测失败，请查看日志：{}",
            failed.join("、")
        ))
    }
}

async fn read(client: &Client, base: &str, path: &str) -> bool {
    let Ok(mut response) = client.get(format!("{base}{path}")).send().await else {
        return false;
    };
    let ok = response.status().is_success();
    let mut bytes = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                bytes += chunk.len();
                if bytes > 8 * 1024 * 1024 {
                    return false;
                }
            }
            Ok(None) => return ok && bytes > 0,
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    #[test]
    fn only_production_atlas_config_is_needed() {
        let config = r#"atlas_url = "https://atlas.xjtu-launcher.cn"
group = "prod"
dns_zone = "hub.xjtu.cn"
atlas_secret = "test"
"#;
        assert!(atlas(config).is_ok());
        assert!(atlas(config.split_once('\n').unwrap().1).is_ok());
        assert!(atlas(&config.replace("prod", "test")).is_err());
        assert!(atlas(&config.replace("atlas.xjtu-launcher.cn", "example.org")).is_err());
    }
}
