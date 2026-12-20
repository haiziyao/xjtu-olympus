//! One normal-user watchdog per session. Only the machine DNS and public leaf
//! require elevation. Neither the TLS private key nor login data leaves Rust.
use crate::{
    DesktopSession, browser_tls,
    directory::{Directory, SUFFIX},
    logs::Logs,
    traced_proxy,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use charon_core::{DnsResponder, DnsServer, serve_https};
use std::{future::pending, net::Ipv4Addr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UdpSocket},
    process::Command,
    sync::oneshot,
    time::timeout,
};

async fn bind() -> Result<(Ipv4Addr, TcpListener, UdpSocket), String> {
    for i in 0..16 {
        let last = if i == 0 {
            2
        } else {
            rand::random::<u8>() % 252 + 3
        };
        let ip = Ipv4Addr::new(127, 0, 0, last);
        if let Ok(tcp) = TcpListener::bind((ip, 443)).await
            && let Ok(udp) = UdpSocket::bind((ip, 53)).await
        {
            return Ok((ip, tcp, udp));
        }
    }
    Err("独立回环 443 或 DNS 53 已被占用，未修改系统".into())
}

fn error(code: i32) -> String {
    match code {
        21 => "另一接入会话正在运行",
        22 => "未确认系统配置恢复，请检查 NRPT、证书及代理例外",
        23 => "Windows 临时站点证书安装失败",
        31 => "Windows 缺少 DnsClient 分域解析命令，未修改系统",
        32 => "无法读取 Windows 分域规则或 hosts，请检查 DNS 客户端服务及权限",
        33 => "Windows 未能写入分域规则，已撤销本次变更，请检查本机策略和权限",
        34 => "已有 DNS 安全策略要求验证或加密，已保留原策略",
        38 => "已有其他子域的 NRPT 规则，未覆盖该站点",
        39 => "旧版 Charon 的 DNS 地址仍在使用，请先退出旧进程再启动接入",
        43 => "Windows 已有 .hub.xjtu.cn 后缀策略，无法确认归属，已保留",
        44 => "Windows 已有 hub.xjtu.cn 根域规则，无法确认归属，已保留",
        53 => "hosts 已有 hub.xjtu.cn 范围内的映射，已保留原映射",
        25 => "Windows 代理例外读写失败",
        26 => "管理员授权取消或无法启动，未重试",
        28 => "系统 DNS 未解析到 Charon，请检查现有 DNS 策略",
        29 => "系统 HTTPS 自检失败，请检查代理、证书和服务状态",
        _ => "Windows 接入进程异常结束",
    }
    .into()
}

fn session_error(code: i32, hosts: &[String]) -> String {
    let domain = |base: i32| {
        hosts
            .get((code - base) as usize)
            .map_or("站点", String::as_str)
    };
    match code {
        35..=37 => format!("{} 已有同名 NRPT 规则，已保留原规则", domain(35)),
        40..=42 => format!(
            "{} 未解析到本地回环，已撤销接入。请检查 DNS 策略或 TUN 接管",
            domain(40)
        ),
        50..=52 => format!("hosts 已有 {} 映射，已保留原映射", domain(50)),
        _ => error(code),
    }
}

async fn watch(
    ip: Ipv4Addr,
    hosts: &[String],
    der: &[u8],
    ready: impl FnOnce(String),
    mut stop: oneshot::Receiver<()>,
) -> Result<(), String> {
    // Only one validated probe is needed. The directory is unbounded and
    // dynamic; never interpolate arbitrary service names into elevated code.
    let probe = hosts.first().ok_or("缺少接入探测域名")?;
    let (label, suffix) = probe.split_once('.').ok_or("无效接入域名")?;
    if suffix != SUFFIX || charon_core::WebZone::new(SUFFIX, ip, [label]).is_err() {
        return Err("无效接入域名".into());
    }
    if stop.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
        return Ok(());
    }
    let params = format!(
        "$address='{ip}';$domains=@('{}');$der='{}';\n",
        probe,
        STANDARD.encode(der)
    );
    let admin = format!(
        "{params}$appPid={};\n{}\n{}",
        std::process::id(),
        include_str!("windows_dns.ps1"),
        include_str!("windows_admin.ps1")
    );
    // Keep the UTF-16 encoded command below the Windows command line limit.
    // Both embedded scripts use only whole-line comments and no here-strings.
    let admin = admin
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let user = format!(
        "{params}$payload=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}'))\n{}\n{}",
        STANDARD.encode(admin),
        include_str!("windows_proxy.ps1"),
        include_str!("windows_user.ps1")
    );
    let exe =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("找不到 Windows 目录")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child=Command::new(exe).creation_flags(0x08000000)
 .args(["-NoLogo","-NoProfile","-NonInteractive","-Command","& ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([Console]::ReadLine()))))"])
 .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|_|"无法启动 Windows PowerShell")?;
    let mut writer = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    writer
        .write_all(format!("{}\n", STANDARD.encode(user)).as_bytes())
        .await
        .map_err(|_| "无法启动系统接入")?;
    let result = tokio::select! {
    _=&mut stop=>Ok(()),
    line=timeout(Duration::from_secs(150),lines.next_line())=>match line{
    Ok(Ok(Some(s))) if s=="READY"=>{
       ready(format!("{ip}:443"));
       tokio::select!{
         _=&mut stop=>Ok(()),
         _=lines.next_line()=>Err(error(0)),
         _=tokio::time::sleep(Duration::from_secs(12*3600))=>Err("接入已到期，请重新启动".into())
       }
    },
    Err(_)=>Err("系统授权或接入超时".into()),
    _=>Err(error(0)),
    }
    };
    drop(writer);
    match timeout(Duration::from_secs(35), child.wait()).await {
        Ok(Ok(status)) if status.success() => result,
        Ok(Ok(status)) => Err(session_error(status.code().unwrap_or(0), hosts)),
        _ => Err(error(22)),
    }
}

fn dns_server(udp: UdpSocket, ip: Ipv4Addr, dir: &Directory) -> std::io::Result<DnsServer> {
    let reader = dir.clone();
    let responder = DnsResponder::live(move || reader.zones_at(ip), 0);
    Ok(DnsServer::from_socket(udp, responder)?.with_miss_handler(dir.miss_handler()))
}

impl DesktopSession {
    pub async fn browser(
        &self,
        logs: Logs,
        ready: impl FnOnce(String),
        mut stop: oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let dir = tokio::select! {
            _ = &mut stop => return Ok(()),
            result = self.directory() => result?,
        };
        let hosts = dir.hosts();
        if hosts.is_empty() {
            return Err("Atlas 当前没有可接入的网页服务".into());
        }
        let (ip, tcp, udp) = bind().await?;
        let (cfg, der) = browser_tls().map_err(|_| "生成站点证书失败")?;
        let dns = dns_server(udp, ip, &dir).map_err(|_| "DNS 初始化失败")?;
        let proxy = traced_proxy(dir, self.ctx.clone(), (ip, 443).into(), logs);
        tokio::select! {
        _=dns.serve_until(pending())=>Err("DNS 服务中断".into()),
        _=serve_https(tcp,proxy.router(),cfg,pending())=>Err("HTTPS 服务中断".into()),
        result=watch(ip,&hosts,&der,ready,stop)=>result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, response::IntoResponse, routing::get};
    use charon_core::{WebProxy, atlas::AtlasClient};
    use std::sync::{
        Arc,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    };
    use std::time::Instant;

    #[test]
    #[ignore = "Windows hosted runner only"]
    fn windows_browser_roundtrip_policy_preflight() {
        // Mock NRPT responses, including a global VPN rule, with no writes.
        let script = concat!(
            include_str!("windows_dns.ps1"),
            r#"
function Get-DnsClientNrptRule { [pscustomobject]@{Namespace='.'} }
function Get-DnsClientNrptPolicy([switch]$Effective) { $policy }
function Add-DnsClientNrptRule { throw 'unexpected write' }
function Remove-DnsClientNrptRule { throw 'unexpected removal' }
$id = [guid]::NewGuid()
$names = @('seed.hub.xjtu.cn')
$policy = [pscustomobject]@{Namespace='.xjtu.cn'}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 0) { exit 1 }
$policy = [pscustomobject]@{Namespace='Seed.Hub.XJTU.CN.'}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 35) { exit 2 }
$policy = [pscustomobject]@{Namespace='added.hub.xjtu.cn'}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 38) { exit 4 }
$policy = [pscustomobject]@{Namespace='.xjtu.cn'; DnsSecValidationRequired=$true}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 34) { exit 3 }
exit 0
"#
        );
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .status()
            .unwrap();
        assert!(status.success(), "DNS policy checks failed: {status}");
    }
    const ADDED: &str = "added.hub.xjtu.cn";

    async fn exercise(
        dir: Directory,
        port: Arc<AtomicU16>,
        fetches: Arc<AtomicUsize>,
    ) -> Result<(), String> {
        // New PowerShell process on each request: no DNS override, custom root,
        // pooled TLS connection or application-level address cache.
        for (value, expected) in [(18080, 2), (18080, 2), (19090, 3), (0, 4)] {
            port.store(value, Ordering::SeqCst);
            // First request resolves a previously unknown host. Repeating it
            // must not fetch Atlas again. Later changes use manual refresh.
            if value != 18080 {
                dir.refresh().await?;
            }
            let script = if value == 0 {
                // Some Windows resolvers retry negative answers. Check the
                // manual refresh count before the final DNS lookup.
                if fetches.load(Ordering::SeqCst) != expected {
                    return Err("Unexpected Atlas load before DNS withdrawal".into());
                }
                format!(
                    r#"
for ($i = 0; $i -lt 10; $i++) {{
    try {{ $ips = [Net.Dns]::GetHostAddresses('{ADDED}') }}
    catch [Net.Sockets.SocketException] {{ exit 0 }}
    if (!$ips.Count) {{ exit 0 }}
    Start-Sleep -Milliseconds 500
}}
exit 1"#
                )
            } else {
                format!(
                    r#"
$ErrorActionPreference = 'Stop'
$r = Invoke-WebRequest -UseBasicParsing -TimeoutSec 10 -Uri 'https://{ADDED}/'
if ($r.Content -ne 'port-{value}') {{ exit 1 }}"#
                )
            };
            let status = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .status()
                .await
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("Windows DNS/HTTPS failed for port {value}"));
            }
            if value != 0 && fetches.load(Ordering::SeqCst) != expected {
                return Err(format!(
                    "Unexpected Atlas load for port {value}: expected {expected} calls, got {}",
                    fetches.load(Ordering::SeqCst)
                ));
            }
            println!("Windows dynamic DNS/HTTPS verified for {ADDED}, port {value}");
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "isolated Windows runner only: modifies DNS and TLS trust"]
    async fn windows_browser_roundtrip() {
        let (ip, tcp, udp) = bind().await.unwrap();
        let port = Arc::new(AtomicU16::new(0));
        let stage = port.clone();
        let fetches = Arc::new(AtomicUsize::new(0));
        let requests = fetches.clone();
        let atlas = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            AtlasClient::new(&format!("http://{}", atlas.local_addr().unwrap()), "prod").unwrap();
        let mock = Router::new().route("/api/v1/nodes", get(move || {
            requests.fetch_add(1, Ordering::SeqCst);
            let value = stage.load(Ordering::SeqCst);
            async move {
                Json(serde_json::json!({"ttl":4,"nodes":[{"group":"prod","campus_ip":"10.0.0.1","services":[
                    {"service_name":"seed","protocol":"http","port":8080,"healthy":true},
                    {"service_name":"added","protocol":"http","port":value.max(1),"healthy":value!=0}
                ]}]}))
            }
        }));
        tokio::spawn(async move { axum::serve(atlas, mock).await.unwrap() });
        let initial = client.fetch(None).await.unwrap().unwrap();
        let (dir, hosts) = Directory::start(client, initial, Ipv4Addr::LOCALHOST).unwrap();
        assert_eq!(hosts, ["seed.hub.xjtu.cn"]);
        let (cfg, der) = browser_tls().unwrap();
        let dns = dns_server(udp, ip, &dir).unwrap();
        let reader = dir.clone();
        let routes = dir.clone();
        let router = WebProxy::with_live_forwarder(
            move || reader.zones(),
            move |host, _| {
                let endpoint = routes.routes().resolve(&host, Instant::now());
                async move {
                    let ep = endpoint.ok_or(axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
                    // The startup probe targets a healthy API with no homepage.
                    if ep.addr.port() == 8080 {
                        return Ok(axum::http::StatusCode::NOT_FOUND.into_response());
                    }
                    Ok(format!("port-{}", ep.addr.port()).into_response())
                }
            },
        )
        .router();
        let (tx, rx) = oneshot::channel();
        let (ready, started) = oneshot::channel();
        let checks = async move {
            started.await.map_err(|_| "watchdog did not start")?;
            let result = exercise(dir, port, fetches).await;
            let _ = tx.send(());
            result
        };
        let watchdog = watch(
            ip,
            &hosts,
            &der,
            |_| {
                let _ = ready.send(());
            },
            rx,
        );
        tokio::select! {
            _=dns.serve_until(pending())=>panic!("DNS stopped"),
            _=serve_https(tcp,router,cfg,pending())=>panic!("HTTPS stopped"),
            results=async { tokio::join!(watchdog, checks) }=>{
                results.0.unwrap();
                results.1.unwrap();
            }
        }
    }
}
