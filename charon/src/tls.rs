//! 本机独立 Root CA 与 `*.<zone>` 本地 HTTPS 终结层（路线 1：零全局 MITM）。
//!
//! 安全边界：
//! - 每台设备在本地独立生成 ECDSA P-256 Root CA（私钥仅存本机 `chmod 600`，永不外发）；
//! - Root CA 内置 X.509 `NameConstraints`（仅允许 `<zone>` 及其子域名），从密码学层面杜绝为任何其他域名签发受信任证书；
//! - 叶子证书有效期 365 天（严格满足 Apple / Chrome ≤ 398 天规范），到期前自动用已有 CA 续签。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoHttpBuilder;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, KeyPair, KeyUsagePurpose, NameConstraints, PKCS_ECDSA_P256_SHA256,
    SanType,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tower::Service;

use crate::error::CharonError;
use crate::platform::validate_zone_name;
use crate::user_config::config_file_path;

/// 本地 Root CA 的固定通用名（供跨平台系统信任库精确识别与清理）
pub const LOCAL_CA_COMMON_NAME: &str = "XJTU-Olympus Charon Local Root CA";

/// 标记当前请求经由本地 HTTPS 443 终结进入（供 `proxy.rs` 保持站内 HTTPS 链接不降级）
#[derive(Debug, Clone, Copy, Default)]
pub struct IsHttps(pub bool);

/// 本地生成的证书文件路径集合
#[derive(Debug, Clone)]
pub struct LocalTlsMaterial {
    pub zone: String,
    pub ca_cert_path: PathBuf,
    pub ca_key_path: PathBuf,
    pub leaf_cert_path: PathBuf,
    pub leaf_key_path: PathBuf,
}

pub fn certs_dir() -> PathBuf {
    config_file_path()
        .parent()
        .map(|p| p.join("certs"))
        .unwrap_or_else(|| std::env::temp_dir().join("xjtu-olympus-certs"))
}

pub fn ca_cert_path() -> PathBuf {
    certs_dir().join("charon-root-ca.crt")
}

/// 幂等确保本机独立 Root CA 与对应 `zone` 的叶子证书就绪（未过期则直接复用）
pub fn ensure_local_tls_material(zone: &str) -> Result<LocalTlsMaterial, CharonError> {
    ensure_local_tls_material_in(&certs_dir(), zone)
}

pub fn ensure_local_tls_material_in(
    dir: &Path,
    zone: &str,
) -> Result<LocalTlsMaterial, CharonError> {
    validate_zone_name(zone)?;
    fs::create_dir_all(dir)
        .map_err(|e| CharonError::PlatformDns(format!("创建本地证书目录失败: {e}")))?;

    let ca_cert_path = dir.join("charon-root-ca.crt");
    let ca_key_path = dir.join("charon-root-ca.key");
    let ca_zone_path = dir.join("charon-root-ca.zone");
    let safe_zone = zone.replace('.', "_");
    let leaf_cert_path = dir.join(format!("server-{safe_zone}.crt"));
    let leaf_key_path = dir.join(format!("server-{safe_zone}.key"));
    let leaf_meta_path = dir.join(format!("server-{safe_zone}.issued"));

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let ca_zone_matches = fs::read_to_string(&ca_zone_path)
        .ok()
        .is_some_and(|s| s.trim() == zone);
    let has_ca = ca_cert_path.exists() && ca_key_path.exists() && ca_zone_matches;

    // 叶子证书 300 天内直接复用；若重新生成了 CA 或临近过期则自动重签
    let leaf_fresh = has_ca
        && leaf_cert_path.exists()
        && leaf_key_path.exists()
        && fs::read_to_string(&leaf_meta_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_some_and(|issued| now_secs.saturating_sub(issued) < 300 * 86_400);

    if has_ca && leaf_fresh {
        return Ok(LocalTlsMaterial {
            zone: zone.to_string(),
            ca_cert_path,
            ca_key_path,
            leaf_cert_path,
            leaf_key_path,
        });
    }

    let (ca_cert, ca_key) = if has_ca {
        let key_pem = fs::read_to_string(&ca_key_path)
            .map_err(|e| CharonError::PlatformDns(format!("读取本地 CA 私钥失败: {e}")))?;
        let key = KeyPair::from_pem(&key_pem)
            .map_err(|e| CharonError::PlatformDns(format!("解析本地 CA 私钥失败: {e}")))?;
        let cert = build_ca_params(zone)?
            .self_signed(&key)
            .map_err(|e| CharonError::PlatformDns(format!("重建本地 Root CA 上下文失败: {e}")))?;
        (cert, key)
    } else {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| CharonError::PlatformDns(format!("生成本地 CA 密钥失败: {e}")))?;
        let cert = build_ca_params(zone)?
            .self_signed(&key)
            .map_err(|e| CharonError::PlatformDns(format!("自签本地 Root CA 失败: {e}")))?;

        write_public_file(&ca_cert_path, cert.pem().as_bytes())?;
        write_secret_file(&ca_key_path, key.serialize_pem().as_bytes())?;
        write_public_file(&ca_zone_path, zone.as_bytes())?;
        (cert, key)
    };

    let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|e| CharonError::PlatformDns(format!("生成站点密钥失败: {e}")))?;
    let leaf_params = build_leaf_params(zone)?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .map_err(|e| CharonError::PlatformDns(format!("签发 *.{zone} 证书失败: {e}")))?;

    write_public_file(&leaf_cert_path, leaf_cert.pem().as_bytes())?;
    write_secret_file(&leaf_key_path, leaf_key.serialize_pem().as_bytes())?;
    write_public_file(&leaf_meta_path, now_secs.to_string().as_bytes())?;

    Ok(LocalTlsMaterial {
        zone: zone.to_string(),
        ca_cert_path,
        ca_key_path,
        leaf_cert_path,
        leaf_key_path,
    })
}

fn build_ca_params(zone: &str) -> Result<CertificateParams, CharonError> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, LOCAL_CA_COMMON_NAME);
    dn.push(DnType::OrganizationName, "XJTU-Olympus Local");
    params.distinguished_name = dn;
    // X.509 NameConstraints：仅允许签发 <zone> 及其所有下级子域名（RFC 5280 §4.2.1.10）
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName(zone.to_string())],
        excluded_subtrees: Vec::new(),
    });
    let now_time = SystemTime::now();
    params.not_before = (now_time - Duration::from_secs(86_400)).into();
    params.not_after = (now_time + Duration::from_secs(3650 * 86_400)).into();
    Ok(params)
}

fn build_leaf_params(zone: &str) -> Result<CertificateParams, CharonError> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::NoCa;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("*.{zone}"));
    dn.push(DnType::OrganizationName, "XJTU-Olympus Local");
    params.distinguished_name = dn;
    params.subject_alt_names = vec![
        SanType::DnsName(
            zone.try_into()
                .map_err(|e| CharonError::PlatformDns(format!("无效域名 SAN {zone}: {e}")))?,
        ),
        SanType::DnsName(
            format!("*.{zone}")
                .try_into()
                .map_err(|e| CharonError::PlatformDns(format!("无效泛域名 SAN *.{zone}: {e}")))?,
        ),
    ];
    let now_time = SystemTime::now();
    // 严格 ≤ 398 天，满足 Apple / Chrome 规范
    params.not_before = (now_time - Duration::from_secs(86_400)).into();
    params.not_after = (now_time + Duration::from_secs(365 * 86_400)).into();
    Ok(params)
}

fn write_public_file(path: &Path, bytes: &[u8]) -> Result<(), CharonError> {
    fs::write(path, bytes)
        .map_err(|e| CharonError::PlatformDns(format!("写入 {} 失败: {e}", path.display())))
}

fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), CharonError> {
    fs::write(path, bytes)
        .map_err(|e| CharonError::PlatformDns(format!("写入 {} 失败: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// 从已落盘的本地证书材料构建 `rustls::ServerConfig`（支持 HTTP/2 + HTTP/1.1）
#[allow(deprecated)]
pub fn build_rustls_server_config(
    material: &LocalTlsMaterial,
) -> Result<Arc<ServerConfig>, CharonError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut cert_chain: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(&material.leaf_cert_path)
            .map_err(|e| CharonError::PlatformDns(format!("读取叶子证书失败: {e}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CharonError::PlatformDns(format!("解析叶子证书 PEM 失败: {e}")))?;

    let ca_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_file_iter(&material.ca_cert_path)
            .map_err(|e| CharonError::PlatformDns(format!("读取本地 CA 证书失败: {e}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CharonError::PlatformDns(format!("解析本地 CA 证书 PEM 失败: {e}")))?;
    cert_chain.extend(ca_certs);

    let key = PrivateKeyDer::from_pem_file(&material.leaf_key_path)
        .map_err(|e| CharonError::PlatformDns(format!("读取站点私钥失败: {e}")))?;

    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| CharonError::PlatformDns(format!("初始化 rustls 协议版本失败: {e}")))?
        .with_no_client_auth()
        .with_single_cert(cert_chain, key)
        .map_err(|e| CharonError::PlatformDns(format!("初始化 rustls ServerConfig 失败: {e}")))?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// 在指定 `TcpListener` 上运行本地 HTTPS（TLS + Axum）摆渡服务，收到 `shutdown` 信号优雅退出
pub async fn serve_https_ferry(
    listener: TcpListener,
    router: Router,
    tls_config: Arc<ServerConfig>,
    mut shutdown: watch::Receiver<bool>,
) {
    let acceptor = TlsAcceptor::from(tls_config);
    let https_router = router.layer(axum::Extension(IsHttps(true)));

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let acceptor = acceptor.clone();
                let app = https_router.clone();
                tokio::spawn(async move {
                    let Ok(tls_stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let io = TokioIo::new(tls_stream);
                    let service = hyper::service::service_fn(move |req: hyper::Request<Incoming>| {
                        let mut app = app.clone();
                        async move {
                            let req = req.map(axum::body::Body::new);
                            app.call(req).await
                        }
                    });
                    let _ = AutoHttpBuilder::new(TokioExecutor::new())
                        .serve_connection_with_upgrades(io, service)
                        .await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_reuses_local_ca_and_wildcard_leaf_cert() {
        let dir = std::env::temp_dir().join(format!(
            "charon-tls-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = ensure_local_tls_material_in(&dir, "hub.xjtu.cn").unwrap();
        assert!(first.ca_cert_path.exists());
        assert!(first.leaf_cert_path.exists());

        let ca_pem_1 = fs::read_to_string(&first.ca_cert_path).unwrap();
        let leaf_pem_1 = fs::read_to_string(&first.leaf_cert_path).unwrap();
        assert!(ca_pem_1.contains("BEGIN CERTIFICATE"));
        assert!(leaf_pem_1.contains("BEGIN CERTIFICATE"));

        // 二次调用应直接复用已有 CA 和叶子证书
        let second = ensure_local_tls_material_in(&dir, "hub.xjtu.cn").unwrap();
        assert_eq!(fs::read_to_string(&second.ca_cert_path).unwrap(), ca_pem_1);
        assert_eq!(
            fs::read_to_string(&second.leaf_cert_path).unwrap(),
            leaf_pem_1
        );

        // 应能成功构建 rustls ServerConfig
        let cfg = build_rustls_server_config(&second).unwrap();
        assert_eq!(cfg.alpn_protocols.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn https_ferry_serves_tls_and_verifies_against_local_ca() {
        let dir = std::env::temp_dir().join(format!(
            "charon-https-e2e-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mat = ensure_local_tls_material_in(&dir, "hub.xjtu.cn").unwrap();
        let srv_cfg = build_rustls_server_config(&mat).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (tx, rx) = watch::channel(false);
        let router = Router::new().route(
            "/ping",
            axum::routing::get(|ext: axum::Extension<IsHttps>| async move {
                if ext.0.0 { "https-ok" } else { "http-only" }
            }),
        );
        let handle = tokio::spawn(serve_https_ferry(listener, router, srv_cfg, rx));

        let ca_pem = fs::read(&mat.ca_cert_path).unwrap();
        let ca_cert = reqwest::Certificate::from_pem(&ca_pem).unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .add_root_certificate(ca_cert)
            .resolve("welcome.hub.xjtu.cn", addr)
            .build()
            .unwrap();

        let resp = client
            .get(format!("https://welcome.hub.xjtu.cn:{}/ping", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "https-ok");

        // macOS 上同时使用原生 Security.framework 校验叶子证书与 NameConstraints 合法性
        #[cfg(target_os = "macos")]
        {
            for host in ["welcome.hub.xjtu.cn", "hub.xjtu.cn"] {
                let out = std::process::Command::new("security")
                    .args([
                        "verify-cert",
                        "-c",
                        &mat.leaf_cert_path.to_string_lossy(),
                        "-r",
                        &mat.ca_cert_path.to_string_lossy(),
                        "-p",
                        "ssl",
                        "-s",
                        host,
                        "-L",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "macOS security verify-cert failed for {host}: {}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }

        let _ = tx.send(true);
        let _ = handle.await;
        let _ = fs::remove_dir_all(&dir);
    }
}
