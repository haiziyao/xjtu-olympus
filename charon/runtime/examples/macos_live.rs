//! Disposable system DNS / HTTPS integration fixture for tests/macos_live.py.
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use axum::{http::StatusCode, response::IntoResponse};
    use charon_core::{DnsResponder, DnsServer, WebProxy, atlas::AtlasClient, serve_https};
    use charon_runtime::{
        directory::{Directory, SUFFIX},
        tls,
    };
    use std::{
        env,
        future::pending,
        io::{self, Write},
        net::IpAddr,
        os::fd::AsFd,
        time::Instant,
    };

    let tcp = std::net::TcpListener::from(io::stdin().as_fd().try_clone_to_owned()?);
    let addr = tcp.local_addr()?;
    let IpAddr::V4(ip) = addr.ip() else {
        return Err("missing IPv4".into());
    };
    if !ip.is_loopback()
        || ip.is_unspecified()
        || ip == std::net::Ipv4Addr::LOCALHOST
        || addr.port() != 443
    {
        return Err("expected dedicated loopback".into());
    }
    tcp.set_nonblocking(true)?;
    let tcp = tokio::net::TcpListener::from_std(tcp)?;
    let port = env::args()
        .nth(1)
        .ok_or("missing Atlas port")?
        .parse::<u16>()?;
    let client = AtlasClient::new(&format!("http://127.0.0.1:{port}"), "test")?;
    let initial = client.fetch(None).await?.ok_or("empty snapshot")?;
    let (directory, _) = Directory::start(client, initial, ip)?;
    let reader = directory.clone();
    let dns = DnsServer::bind(15353, DnsResponder::live(move || reader.zones(), 0))
        .await?
        .with_miss_handler(directory.miss_handler());
    let mut manual = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
    let refresh = directory.clone();
    let reader = directory.clone();
    // Return the endpoint selected from the latest Atlas snapshot without
    // contacting a campus network or using real login credentials.
    let proxy = WebProxy::with_live_forwarder(
        move || reader.zones(),
        move |name, _| {
            let routes = directory.routes();
            async move {
                let endpoint = routes
                    .resolve(&name, Instant::now())
                    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
                Ok(endpoint.addr.to_string().into_response())
            }
        },
    );
    let (cfg, der) = tls(&[format!("*.{SUFFIX}")], None)?;
    io::stdout().write_all(&(der.len() as u32).to_be_bytes())?;
    io::stdout().write_all(&der)?;
    io::stdout().flush()?;
    tokio::select! {
        result = async {
            while manual.recv().await.is_some() {
                refresh.refresh().await.map_err(io::Error::other)?;
            }
            Err::<(), _>(io::Error::other("Refresh control closed"))
        } => result?,
        r=dns.serve_until(pending())=>r?,
        r=serve_https(tcp,proxy.router(),cfg,pending())=>r?,
    }
    Ok(())
}
