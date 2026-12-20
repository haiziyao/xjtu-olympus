//! macOS: the unprivileged UI owns the DNS and HTTPS servers and the WebVPN
//! session. A one-shot privileged helper passes a listener, never the TLS key.
use crate::{
    DesktopSession, browser_tls,
    desktop::configured_client,
    directory::Directory,
    logs::{Filter, Logs},
    traced_proxy,
};
use charon_core::{DnsResponder, DnsServer, serve_https};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
use std::{
    future::pending,
    io::{self, IoSliceMut},
    mem::MaybeUninit,
    net::Ipv4Addr,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener, UnixStream},
    process::Command,
    time::timeout,
};

const SCRIPT: &str = r#"on run argv
set cmd to "/usr/bin/python3 -ISB -X utf8 -c " & quoted form of (item 1 of argv) & " " & quoted form of (item 2 of argv) & " " & quoted form of (item 3 of argv) & " " & quoted form of (item 4 of argv)
with timeout of 45000 seconds
do shell script cmd with administrator privileges with prompt ("Charon 将启用独立回环 443 端口、hub.xjtu.cn 分域 DNS、*.hub.xjtu.cn 的临时系统 SSL 信任（所有用户）和 Wi-Fi 代理例外。停止接入时撤销。")
end timeout
end run"#;

fn helper() -> String {
    // Embed at build time. Do not run a mutable user-supplied script as root.
    let shared = include_str!("../../core/examples/openlife_macos.py");
    let (imports, body) = shared.split_once("sys.path.append").unwrap();
    let (_, functions) = body
        .split_once("from macos_recovery import locked")
        .unwrap();
    let (functions, _) = functions.split_once("def supervise(").unwrap();
    [
        imports,
        include_str!("../../core/examples/macos_recovery.py"),
        include_str!("../../core/examples/macos_bypass.py"),
        functions,
        include_str!("browser_macos.py"),
    ]
    .join("\n")
}

fn helper_error(tag: u8) -> &'static str {
    match tag {
        b'J' => "无法锁定接入状态目录或读取恢复记录",
        b'V' => "上次接入的系统配置恢复失败",
        b'H' => "自检域名不属于 hub.xjtu.cn",
        b'P' => "系统代理策略冲突，请检查 PAC 或自动代理发现",
        b'B' => "独立回环地址或 443 绑定失败",
        b'F' => "系统辅助进程传递监听器失败",
        b'D' => "分域 DNS 配置不兼容，未覆盖原文件",
        b'N' => "系统 DNS 未解析到独立回环地址",
        b'C' => "临时站点证书校验或安装失败",
        b'W' => "Wi-Fi 代理例外写入或校验失败",
        b'U' => "系统辅助进程字符编码错误",
        b'A' => "独立回环监听端口已被占用",
        b'Q' => "系统辅助进程访问被拒绝",
        b'I' => "系统 ifconfig 操作独立回环失败",
        b'K' => "无法读取系统证书列表",
        b'G' => "当前登录会话无法显示系统证书授权",
        b'T' => "macOS 未允许临时 HTTPS 证书信任",
        b'Y' => "无法撤销上次的 HTTPS 证书，已保留恢复记录",
        b'M' => "另一个 Charon 正在接入，已保留原有配置",
        b'L' => "系统未传回监听器描述符",
        _ => "系统辅助进程断开或通信格式无效",
    }
}

fn receive_socket(stream: &UnixStream) -> io::Result<std::net::TcpListener> {
    let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut buf);
    let mut tag = [0u8];
    recvmsg(
        stream,
        &mut [IoSliceMut::new(&mut tag)],
        &mut control,
        RecvFlags::DONTWAIT,
    )?;
    let mut fd = None;
    for msg in control.drain() {
        if let RecvAncillaryMessage::ScmRights(mut list) = msg {
            fd = list.next();
        }
    }
    let fd = fd
        .filter(|_| tag == *b"L")
        .ok_or_else(|| io::Error::other(helper_error(tag[0])))?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    Ok(std::net::TcpListener::from(fd))
}

fn register(entry: std::net::TcpListener) -> io::Result<TcpListener> {
    let addr = entry.local_addr()?;
    if !matches!(addr,std::net::SocketAddr::V4(a) if matches!(a.ip().octets(),[127,0,0,2..=254]) && a.port()==443)
    {
        return Err(io::Error::other("独立回环入口不合法"));
    }
    entry.set_nonblocking(true)?;
    TcpListener::from_std(entry)
}

async fn accept(listener: UnixListener) -> io::Result<(UnixStream, TcpListener)> {
    let (control, _) = listener.accept().await?;
    let peer = control
        .peer_cred()
        .map_err(|e| io::Error::other(format!("读取系统辅助进程身份失败：{e}")))?;
    if peer.uid() != 0 {
        return Err(io::Error::other("辅助进程未以管理员身份运行"));
    }
    let entry = control
        .async_io(tokio::io::Interest::READABLE, || receive_socket(&control))
        .await?;
    Ok((control, register(entry)?))
}

async fn verify(host: &str, addr: std::net::SocketAddr, logs: &Logs) -> Result<(), String> {
    // The first live service may be an API with no route at "/". Require a
    // real system-trusted HTTPS request to this listener, not a particular
    // upstream status. Discard its body and never follow a redirect.
    let recent = || {
        logs.query(Filter {
            domain: Some(host),
            ..Default::default()
        })
    };
    let previous = recent().iter().map(|entry| entry.id).max();
    let status = Command::new("/usr/bin/nscurl")
        .args(["--ignore-location", "-o", "-", &format!("https://{host}/")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|_| "无法执行系统 HTTPS 自检")?;
    if !status.success()
        || !recent().iter().any(|entry| {
            previous.is_none_or(|id| entry.id > id)
                && entry.listener == addr
                && entry.method == "GET"
                && entry.path == "/"
                && entry.status.is_some()
        })
    {
        return Err("系统 HTTPS 自检失败，请检查系统代理或证书".into());
    }
    Ok(())
}

impl DesktopSession {
    /// One explicit user action starts one authorization. Dropping this
    /// future closes the private control socket, which triggers cleanup.
    pub async fn browser(
        &self,
        logs: Logs,
        ready: impl FnOnce(String),
        mut stop: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let client = configured_client().await?;
        let snapshot = tokio::select! {
            _ = &mut stop => return Ok(()),
            result = client.fetch(None) => result,
        }
        .map_err(|_| "Atlas 目录获取失败")?
        .ok_or("缺少服务目录")?;
        let (dir, hosts) = Directory::start(client, snapshot, Ipv4Addr::LOCALHOST)
            .map_err(|_| "没有可用的网页服务")?;
        let (cfg, der) = browser_tls().map_err(|_| "无法生成临时证书")?;
        let socket = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 15353))
            .await
            .map_err(|_| "DNS 端口 15353 已占用，未修改系统")?;
        let tmp = tempfile::Builder::new()
            .prefix("charon-")
            .tempdir_in("/tmp")
            .map_err(|_| "无法创建控制目录")?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "无法限制控制目录访问权限")?;
        let path = tmp.path().join("control");
        let listener = UnixListener::bind(&path).map_err(|_| "无法绑定控制通道")?;
        use std::fmt::Write;
        let mut cert = String::with_capacity(der.len() * 2);
        for byte in der {
            write!(cert, "{byte:02x}").unwrap();
        }
        if stop.try_recv() != Err(tokio::sync::oneshot::error::TryRecvError::Empty) {
            return Ok(());
        }
        let mut child = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(SCRIPT)
            .arg(helper())
            .arg(&path)
            .arg(&hosts[0])
            .arg(cert)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "无法发起系统授权")?;
        let (mut ctrl, tcp) = tokio::select! {
            _=&mut stop=>{let _=child.kill().await;return Ok(())},
            _=child.wait()=>return Err("授权取消或系统接入失败，未自动重试".into()),
            result=timeout(Duration::from_secs(150),accept(listener))=>match result {
                Ok(result)=>result.map_err(|e|format!("接入失败：{e}"))?,
                Err(_)=>{let _=child.kill().await;return Err("系统授权超时".into())}
            },
        };
        let addr = tcp.local_addr().map_err(|_| "无法读取回环地址")?;
        let std::net::IpAddr::V4(ip) = addr.ip() else {
            return Err("无效回环地址".into());
        };
        let reader = dir.clone();
        let dns =
            DnsServer::from_socket(socket, DnsResponder::live(move || reader.zones_at(ip), 0))
                .map_err(|_| "DNS 初始化失败")?;
        let proxy = traced_proxy(dir, self.ctx.clone(), addr, logs.clone());
        let result = tokio::select! {
            _=&mut stop=>Ok(()),
            _=dns.serve_until(pending())=>Err("DNS 监听异常结束".into()),
            _=serve_https(tcp,proxy.router(),cfg,pending())=>Err("HTTPS 监听异常结束".into()),
            result=async {
                ctrl.write_all(b"S").await.map_err(|_|"控制通道中断")?;
                let tag=timeout(Duration::from_secs(140),ctrl.read_u8()).await.map_err(|_|"系统设置超时")?.map_err(|_|"接入失败，请检查 DNS、证书或代理例外")?;
                if tag!=b'R'{return Err(helper_error(tag).into())}
                timeout(Duration::from_secs(55),verify(&hosts[0],addr,&logs)).await.map_err(|_|"系统 HTTPS 自检超时")??;
                ready(addr.to_string());
                if let Ok(tag)=ctrl.read_u8().await && tag!=b'X' { return Err(helper_error(tag).into()); }
                Err("系统接入已结束或到期，请重新启动接入".into())
            }=>result,
        };
        let _ = ctrl.shutdown().await;
        match timeout(Duration::from_secs(35), child.wait()).await {
            Ok(Ok(status)) if status.success() => result,
            _ => Err(format!(
                "{}，未确认系统配置恢复，请检查网络设置",
                result.err().as_deref().unwrap_or("服务已停止")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_privileged_script_without_executing_it() {
        let d = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(d.path().join("test.scpt"))
            .args(["-e", SCRIPT])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn embedded_python_passes_listener_and_rolls_back_on_disconnect() {
        // Exercise the production runner and framing without invoking authorization,
        // writing system settings, or binding any privileged ports.
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let path = tmp.path().join("test.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let python = helper();
        let (code, _) = python.split_once("if __name__ == '__main__':").unwrap();
        let code = code.to_owned() + include_str!("../tests/desktop_helper.py");
        let script = SCRIPT.lines().take(2).collect::<Vec<_>>().join("\n")
            + "\ndo shell script cmd\nend run";
        assert!(!script.contains("administrator privileges"));
        let mut child = Command::new("/usr/bin/osascript")
            .args(["-e", &script, &code])
            .arg(&path)
            .args(["new-service.hub.xjtu.cn", "1234"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(Duration::from_secs(10), async {
            let (mut ctrl, _) = listener.accept().await.unwrap();
            let tcp = ctrl
                .async_io(tokio::io::Interest::READABLE, || receive_socket(&ctrl))
                .await
                .unwrap();
            assert!(tcp.local_addr().unwrap().ip().is_loopback());
            let _conn = std::net::TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
            ctrl.write_all(b"S").await.unwrap();
            assert_eq!(ctrl.read_u8().await.unwrap(), b'R');
            drop(ctrl);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
    }
}
