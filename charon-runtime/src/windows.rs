//! One normal-user watchdog per session. Only the machine DNS and public leaf
//! require elevation. Neither the TLS private key nor login data leaves Rust.
use crate::{
    DesktopSession, desktop::configured_client, directory::Directory, logs::Logs, tls, traced_proxy,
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
        if let Ok(tcp) = TcpListener::bind((ip, 443)).await {
            if let Ok(udp) = UdpSocket::bind((ip, 53)).await {
                return Ok((ip, tcp, udp));
            }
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
    if hosts.is_empty()
        || !hosts.iter().all(|h| {
            crate::SERVICES
                .iter()
                .any(|s| *h == format!("{s}.hub.xjtu.cn"))
        })
    {
        return Err("无效接入域名".into());
    }
    if stop.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
        return Ok(());
    }
    let params = format!(
        "$address='{ip}';$domains=@('{}');$der='{}';\n",
        hosts.join("','"),
        STANDARD.encode(der)
    );
    let admin = format!(
        "{params}{}\n{}",
        include_str!("windows_dns.ps1"),
        include_str!("windows_admin.ps1")
    );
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

impl DesktopSession {
    pub async fn browser(
        &self,
        logs: Logs,
        ready: impl FnOnce(String),
        mut stop: oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let client = configured_client().await?;
        let snapshot = tokio::select! {_=&mut stop=>return Ok(()),r=client.fetch(None)=>r}
            .map_err(|_| "Atlas 目录获取失败")?
            .ok_or("缺少服务目录")?;
        let (ip, tcp, udp) = bind().await?;
        let (dir, hosts) =
            Directory::start(client, snapshot, ip).map_err(|_| "没有可接入网页服务")?;
        let (cfg, der) = tls(&hosts, None).map_err(|_| "生成站点证书失败")?;
        let reader = dir.clone();
        let dns = DnsServer::from_socket(udp, DnsResponder::live(move || reader.zones(), 0))
            .map_err(|_| "DNS 初始化失败")?;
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
    use charon_core::{WebZone, WebZones};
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
$names = @('welcome.hub.xjtu.cn','openlife.hub.xjtu.cn')
$policy = [pscustomobject]@{Namespace='.xjtu.cn'}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 0) { exit 1 }
$policy = [pscustomobject]@{Namespace='OpenLife.Hub.XJTU.CN.'}
if ((Test-CharonDns '127.0.0.2' $names $id) -ne 36) { exit 2 }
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
    #[tokio::test]
    #[ignore = "isolated Windows runner only: modifies DNS and TLS trust"]
    async fn windows_browser_roundtrip() {
        let (ip, tcp, udp) = bind().await.unwrap();
        let hosts = vec!["openlife.hub.xjtu.cn".to_string()];
        let (cfg, der) = tls(&hosts, None).unwrap();
        let zones =
            WebZones::new([WebZone::new("hub.xjtu.cn", ip, ["openlife"]).unwrap()]).unwrap();
        let dns = DnsServer::from_socket(udp, DnsResponder::new(zones, 0)).unwrap();
        let router = axum::Router::new().route("/", axum::routing::get(|| async { "Charon" }));
        let (tx, rx) = oneshot::channel();
        let mut verified = false;
        tokio::select! {
        _=dns.serve_until(pending())=>panic!("DNS stopped"),
        _=serve_https(tcp,router,cfg,pending())=>panic!("HTTPS stopped"),
        result=watch(ip,&hosts,&der,|_|{verified=true;tx.send(()).unwrap()},rx)=>result.unwrap()
        }
        assert!(verified);
    }
}
