#![forbid(unsafe_code)]
mod archive;
#[cfg(target_os = "macos")]
pub mod browser;
pub mod desktop;
pub mod directory;
mod transport;
use axum::http::StatusCode;
use charon_core::WebProxy;
pub use desktop::{DEFAULT_ATLAS_URL, DesktopSession};
use std::{fs, io::Write, net::SocketAddr, sync::Arc};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
#[cfg(any(windows, target_os = "macos"))]
fn browser_tls() -> Result<(Arc<rustls::ServerConfig>, Vec<u8>)> {
    tls(&[format!("*.{}", directory::SUFFIX)], None)
}
pub mod logs;

use xjtu_login_core::{Account, AccountContext};

/// 每次登录创建独立上下文。失败时不覆盖已有会话，不在本库持久化密码。
pub async fn login(
    username: &str,
    password: String,
) -> Result<AccountContext, Box<dyn std::error::Error + Send + Sync>> {
    let ctx = AccountContext::new(Account::new(username, password)?)?;
    ctx.login_webvpn().await?;
    Ok(ctx)
}

#[doc(hidden)]
pub fn tls(
    hosts: &[String],
    path: Option<&std::ffi::OsStr>,
) -> Result<(Arc<rustls::ServerConfig>, Vec<u8>)> {
    use rcgen::{
        CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
    };
    let mut params = CertificateParams::new(hosts.to_vec())?;
    params
        .distinguished_name
        .push(DnType::CommonName, hosts[0].clone());
    params.not_before = time::OffsetDateTime::now_utc() - time::Duration::minutes(1);
    params.not_after = params.not_before + time::Duration::hours(24);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let der = cert.der().to_vec();
    if let Some(file) = path {
        fs::File::create_new(file)?.write_all(&der)?;
    }
    #[allow(deprecated, reason = "与工作区使用相同的 ring 后端")]
    let provider = rustls::crypto::ring::default_provider();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
    Ok((Arc::new(cfg), der))
}

/// 命令行与桌面探测共享相同的服务路由、转发和日志路径。
pub fn traced_proxy(
    dir: directory::Directory,
    ctx: AccountContext,
    addr: SocketAddr,
    logs: logs::Logs,
) -> WebProxy {
    let selector = transport::Selector::default();
    let reader = dir.clone();
    WebProxy::with_live_forwarder(
        move || reader.zones(),
        move |host, req| {
            let selector = selector.clone();
            let dir = dir.clone();
            let ctx = ctx.clone();
            let routes = dir.routes();
            let mut trace = logs.begin(addr, host.clone(), req.method(), req.uri().path());
            async move {
                let Some(ep) = routes.resolve(&host, std::time::Instant::now()) else {
                    return Err(trace.fail(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "服务已下线或 Atlas 目录过期",
                    ));
                };

                let response =
                    transport::forward(&ctx, ep, &selector, req, &routes.names, &mut trace).await;
                match response {
                    Ok(response) => Ok(trace.response(response)),
                    Err(error) => {
                        if error.refresh_worthy() {
                            dir.report_failure();
                        }
                        Err(trace.fail(error.status, error.reason))
                    }
                }
            }
        },
    )
}

#[cfg(windows)]
mod windows;
