#![forbid(unsafe_code)]
use charon_core::atlas::AtlasClient;
use std::{env, fs, io, path::PathBuf};
use xjtu_login_core::{Account, AccountContext};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(serde::Deserialize)]
struct Settings {
    atlas_url: Option<String>,
    atlas_secret: String,
    group: String,
    dns_zone: String,
    username: String,
    password: String,
}
fn config() -> Result<(AtlasClient, AccountContext)> {
    let path = PathBuf::from(env::var_os("HOME").ok_or("未设置 HOME")?)
        .join(".config/xjtu-olympus/charon.toml");
    let raw = Zeroizing::new(fs::read_to_string(path)?);
    let cfg: Settings = toml::from_str(&raw).map_err(|_| "Charon 配置格式不正确")?;
    let url = cfg
        .atlas_url
        .as_deref()
        .unwrap_or(charon_runtime::DEFAULT_ATLAS_URL);
    if url.trim_end_matches('/') != charon_runtime::DEFAULT_ATLAS_URL
        || cfg.dns_zone != "hub.xjtu.cn"
    {
        return Err("请核对 Atlas 地址和私有域".into());
    }
    let secret = Zeroizing::new(cfg.atlas_secret);
    Ok((
        AtlasClient::new(url, &cfg.group, &secret)?,
        AccountContext::new(Account::new(&cfg.username, cfg.password)?)?,
    ))
}

use axum::http::StatusCode;
use charon_core::{DnsResponder, DnsServer, serve_https};
use charon_runtime::{directory::Directory, tls, traced_proxy};
use std::{future::pending, io::Write, net::Ipv4Addr, time::Duration};
use tokio::net::TcpListener;

#[cfg(unix)]
fn inherited() -> Result<TcpListener> {
    use std::os::fd::AsFd;
    let listener = std::net::TcpListener::from(io::stdin().as_fd().try_clone_to_owned()?);
    let addr = listener.local_addr()?;
    if !matches!(addr.ip(),std::net::IpAddr::V4(ip) if ip.is_loopback() && ip!=Ipv4Addr::LOCALHOST)
        || addr.port() != 443
    {
        return Err("需要独立回环 443".into());
    }
    listener.set_nonblocking(true)?;
    Ok(TcpListener::from_std(listener)?)
}
#[cfg(not(unix))]
fn inherited() -> Result<TcpListener> {
    Err("当前仅支持 macOS 监督器".into())
}

async fn watchdog() -> io::Result<()> {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        writeln!(io::stdout(), "alive")?;
    }
}

async fn check(hosts: &[String], addr: std::net::SocketAddr, der: &[u8]) -> Result<()> {
    for host in hosts {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve(host, addr)
            .add_root_certificate(reqwest::Certificate::from_der(der)?)
            .timeout(Duration::from_secs(50))
            .build()?;
        let r = client
            .get(format!("https://{host}:{}/", addr.port()))
            .send()
            .await?
            .error_for_status()?;
        let status = r.status();
        let html = r.text().await?;
        println!(
            "unresolved webvpn refs: {} fetch calls: {}",
            html.matches("webvpn.").count(),
            html.matches("fetch(").count()
        );
        let marker = match host.split('.').next() {
            Some("chat") => "Chat ·",
            Some("openlife") => "OpenLife ·",
            _ => "Welcome ·",
        };
        println!(
            "{host} {status} bytes={} title={} vpn_runtime={}",
            html.len(),
            html.contains(marker),
            html.contains("/wengine-vpn/") || html.contains("vpn_eval(")
        );
        if status != StatusCode::OK
            || !html.contains(marker)
            || html.contains("/wengine-vpn/")
            || html.contains("vpn_eval(")
        {
            return Err("首页检查未通过".into());
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let probe = args == ["--check"];
    let (entry, port, cert_file) = if probe {
        (TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?, 0, None)
    } else if args.len() == 4 && args[1] == "15353" && args[2] == "inherited" {
        (inherited()?, 15353, Some(args[3].as_os_str()))
    } else {
        return Err("请使用 --check 或通过 macOS 启动脚本运行".into());
    };
    let addr = entry.local_addr()?;
    let std::net::IpAddr::V4(ip) = addr.ip() else {
        return Err("需要 IPv4".into());
    };
    let (client, ctx) = config()?;
    let snapshot = client.fetch(None).await?.ok_or("Atlas 缺少初始快照")?;
    let (dir, hosts) = Directory::start(client, snapshot, ip)?;
    let (cfg, der) = tls(&hosts, cert_file)?;
    let reader = dir.clone();
    let dns = DnsServer::bind(port, DnsResponder::live(move || reader.zones(), 0)).await?;
    let logs = if probe {
        charon_runtime::logs::Logs::memory()
    } else {
        charon_runtime::logs::default_dir()
            .and_then(charon_runtime::logs::Logs::open)
            .unwrap_or_else(|_| {
                eprintln!("日志目录不可用，本次只记录内存日志");
                charon_runtime::logs::Logs::memory()
            })
    };
    let proxy = traced_proxy(dir, ctx, addr, logs.clone());
    println!(
        "dns={} https={addr} upstream=atlas hosts={}",
        dns.local_addr(),
        hosts.join(",")
    );
    tokio::select! {
        r=dns.serve_until(pending())=>r?,
        r=serve_https(entry,proxy.router(),cfg,pending())=>r?,
        r=tokio::signal::ctrl_c()=>r?,
        r=watchdog(),if !probe=>r?,
        r=check(&hosts,addr,&der),if probe=>{
            eprintln!("请求日志概览 {}",serde_json::to_string(&logs.overview())?);
            for entry in logs.query(Default::default()){
                eprintln!("{} {:?} {:?} {}ms {}",entry.domain,entry.channel,entry.status,entry.elapsed_ms,entry.error.as_deref().unwrap_or(""));
            }
            r?;
        },
    }
    Ok(())
}
