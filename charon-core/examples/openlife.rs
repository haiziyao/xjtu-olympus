//! 仅用于本地验收。启动一个静态 HTTP 上游和 Charon 的 DNS、HTTPS 入口。
//! 不安装证书，不修改系统设置。参数依次为 HTML 路径、DNS 端口、HTTPS 端口和公开 DER 输出路径。
//! 仅 HTML 路径必填。Unix 下指定 inherited 可通过标准输入接收 独立回环地址上的 443 监听器。
use std::{env, error::Error, fs, future::pending, net::Ipv4Addr, path::Path, sync::Arc};

use axum::{Router, body::Bytes, http::header, routing::get};
use charon_core::{DnsResponder, DnsServer, WebProxy, WebZone, WebZones, serve_https};
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose};
use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use std::{ffi::OsStr, io::Write};
use time::{Duration, OffsetDateTime};
use tokio::net::TcpListener;

const HOST: &str = "openlife.hub.xjtu.cn";
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn site(html: &Path) -> std::io::Result<Router> {
    let index = Bytes::from(fs::read(html)?);
    let mut router = Router::new().route(
        "/",
        get(move || async move {
            println!("upstream GET /");
            (
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                index,
            )
        }),
    );
    // 演示只允许欢迎页引用的三个固定资源。路径不由请求方拼装。
    let root = html.canonicalize()?.parent().unwrap().to_owned();
    for (path, mime) in [
        ("/styles.css", "text/css"),
        ("/assets/launcher-icon.png", "image/png"),
        ("/assets/campus-path.webp", "image/webp"),
    ] {
        let file = root.join(&path[1..]);
        if !file.try_exists()? || !file.canonicalize()?.starts_with(&root) {
            continue;
        }
        let data = Bytes::from(fs::read(file)?);
        router = router.route(
            path,
            get(move || async move {
                println!("upstream GET {path}");
                ([(header::CONTENT_TYPE, mime)], data)
            }),
        );
    }
    Ok(router)
}

fn port(value: Option<&OsStr>) -> Result<u16, std::num::ParseIntError> {
    value.map_or(Ok(0), |arg| arg.to_string_lossy().parse())
}

async fn https_listener(arg: Option<&OsStr>) -> Result<TcpListener, Box<dyn Error>> {
    #[cfg(unix)]
    if arg == Some(OsStr::new("inherited")) {
        use std::os::fd::AsFd;
        let fd = std::io::stdin().as_fd().try_clone_to_owned()?;
        let listener = std::net::TcpListener::from(fd);
        let addr = listener.local_addr()?;
        if !(matches!(addr.ip(), std::net::IpAddr::V4(ip) if ip.is_loopback() && ip != LOCAL)
            && addr.port() == 443)
        {
            return Err("继承的监听器必须绑定 独立回环地址上的 443".into());
        }
        listener.set_nonblocking(true)?;
        return Ok(TcpListener::from_std(listener)?);
    }
    let port = port(arg)?;
    if matches!(port, 80 | 443) {
        return Err("默认回环地址的 80 和 443 保留给其他程序".into());
    }
    Ok(TcpListener::bind((LOCAL, port)).await?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let file = args.next().ok_or("需要指定本地 HTML 文件路径")?;
    let dns_port = port(args.next().as_deref())?;
    let https = args.next();
    let cert_path = args.next();
    if args.next().is_some() {
        return Err("参数过多".into());
    }
    let upstream = site(Path::new(&file))?;
    let backend = TcpListener::bind((LOCAL, 0)).await?;
    let entry = https_listener(https.as_deref()).await?;
    let std::net::IpAddr::V4(web_ip) = entry.local_addr()?.ip() else {
        return Err("需要 IPv4 回环地址".into());
    };
    let web = WebZone::new("hub.xjtu.cn", web_ip, ["openlife"])?;
    let zones = WebZones::new([web])?;
    let proxy = WebProxy::new(zones.clone(), [(HOST.to_owned(), backend.local_addr()?)])?;
    let mut params = CertificateParams::new(vec![HOST.into()])?;
    params.distinguished_name.push(DnType::CommonName, HOST);
    params.not_before = OffsetDateTime::now_utc();
    params.not_after = params.not_before + Duration::hours(24);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key_pair = KeyPair::generate()?;
    let cert = params.self_signed(&key_pair)?;
    #[allow(deprecated, reason = "仅供本机演示，使用工作区的 ring 后端")]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key_pair.serialize_der()).into(),
        )?;
    let dns = DnsServer::bind(dns_port, DnsResponder::new(zones, 0)).await?;
    if let Some(path) = cert_path {
        fs::File::create_new(path)?.write_all(cert.der())?;
    }
    println!(
        "dns={} https={} upstream={}",
        dns.local_addr(),
        entry.local_addr()?,
        backend.local_addr()?
    );
    tokio::select! {
        result = axum::serve(backend, upstream) => result?,
        result = serve_https(entry, proxy.router(), Arc::new(tls), pending()) => result?,
        result = dns.serve_until(pending()) => result?,
        result = tokio::signal::ctrl_c() => result?,
    }
    Ok(())
}
