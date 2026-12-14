#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

pub mod state;

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::config::FERRY_LOOPBACK_IP;
use crate::error::CharonError;
use crate::platform::state::{ConfigPhase, DnsPlatformState};

#[derive(Debug, Clone)]
pub struct SplitDnsStatus {
    pub backend: String,
    pub zone: String,
    pub installed: bool,
    pub managed_by_charon: bool,
    pub detail: String,
}

/// 严格校验私有域名后缀格式（仅允许小写字母、数字、点、短横线，且禁止路径穿越）
pub fn validate_zone_name(zone: &str) -> Result<(), CharonError> {
    if zone.is_empty()
        || zone.len() > 253
        || zone.starts_with('.')
        || zone.ends_with('.')
        || zone.contains("..")
        || !zone.contains('.')
        || !zone
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return Err(CharonError::PlatformDns(format!(
            "非法的私有 DNS 命名空间: {zone}"
        )));
    }
    Ok(())
}

/// 探测一个 80 端口未被占用的专属回环地址（默认 `127.0.254.1` 起步，冲突自动顺延）
pub fn pick_available_ferry_ip() -> Ipv4Addr {
    #[cfg(target_os = "macos")]
    {
        macos::pick_available_ferry_ip()
    }
    #[cfg(target_os = "linux")]
    {
        linux::pick_available_ferry_ip()
    }
    #[cfg(target_os = "windows")]
    {
        windows::pick_available_ferry_ip()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        FERRY_LOOPBACK_IP
    }
}

pub fn split_dns_status(zone: &str) -> Result<SplitDnsStatus, CharonError> {
    validate_zone_name(zone)?;
    #[cfg(target_os = "macos")]
    {
        macos::status(zone)
    }
    #[cfg(target_os = "linux")]
    {
        linux::status(zone)
    }
    #[cfg(target_os = "windows")]
    {
        windows::status(zone)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(SplitDnsStatus {
            backend: "unsupported".to_string(),
            zone: zone.to_string(),
            installed: false,
            managed_by_charon: false,
            detail: "当前平台暂未实现自动 Split DNS".to_string(),
        })
    }
}

/// 幂等安装局部 Split DNS 规则并写入事务状态文件（CLI 兼容接口）
pub fn install_split_dns(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    validate_zone_name(zone)?;

    let mut st = DnsPlatformState {
        schema_version: 2,
        owner_pid: std::process::id(),
        backend: current_backend_name().to_string(),
        zone: zone.to_string(),
        listen_ip: ip.to_string(),
        listen_port: port,
        phase: ConfigPhase::Applying,
        bypass_services: Vec::new(),
        port80_bridge: false,
        ferry_ip: FERRY_LOOPBACK_IP.to_string(),
    };
    let _ = state::save_state(&st);

    let res: Result<Vec<String>, CharonError> = {
        #[cfg(target_os = "macos")]
        {
            macos::install(zone, ip, port, allow_gui_prompt)
        }
        #[cfg(target_os = "linux")]
        {
            linux::install(zone, ip, port, allow_gui_prompt).map(|()| Vec::new())
        }
        #[cfg(target_os = "windows")]
        {
            windows::install(zone, ip, port, allow_gui_prompt).map(|()| Vec::new())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (ip, port, allow_gui_prompt);
            Err(CharonError::PlatformDns(
                "当前操作系统暂未实现自动 Split DNS 安装".into(),
            ))
        }
    };

    match res {
        Ok(services) => {
            st.phase = ConfigPhase::Active;
            st.bypass_services = services;
            let _ = state::save_state(&st);
            Ok(())
        }
        Err(err) => {
            state::remove_state();
            Err(err)
        }
    }
}

/// 一键开启「校园通道」：局部 Split DNS + 系统代理绕过 + 本地 Root CA 信任 + 免端口 80/443 转发桥（Windows 同步转发 UDP 53）
#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
    https_target_port: Option<u16>,
    ca_cert_path: Option<&Path>,
    bridge_exe: &Path,
    allow_gui_prompt: bool,
) -> Result<PathBuf, CharonError> {
    validate_zone_name(zone)?;

    let owner_pid = std::process::id();
    let token_path = state::bridge_token_path(owner_pid);
    if let Some(parent) = token_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&token_path, format!("{owner_pid}\n"))
        .map_err(|e| CharonError::PlatformDns(format!("写入桥接保活标记失败: {e}")))?;

    let mut st = DnsPlatformState {
        schema_version: 2,
        owner_pid,
        backend: current_backend_name().to_string(),
        zone: zone.to_string(),
        listen_ip: dns_ip.to_string(),
        listen_port: dns_port,
        phase: ConfigPhase::Applying,
        bypass_services: Vec::new(),
        port80_bridge: true,
        ferry_ip: ferry_ip.to_string(),
    };
    let _ = state::save_state(&st);

    let res: Result<Vec<String>, CharonError> = {
        #[cfg(target_os = "macos")]
        {
            macos::enable_campus_channel(
                zone,
                dns_ip,
                dns_port,
                ferry_ip,
                http_target_port,
                https_target_port,
                ca_cert_path,
                bridge_exe,
                owner_pid,
                &token_path,
                allow_gui_prompt,
            )
        }
        #[cfg(target_os = "linux")]
        {
            linux::enable_campus_channel(
                zone,
                dns_ip,
                dns_port,
                ferry_ip,
                http_target_port,
                https_target_port,
                ca_cert_path,
                bridge_exe,
                owner_pid,
                &token_path,
                allow_gui_prompt,
            )
            .map(|()| Vec::new())
        }
        #[cfg(target_os = "windows")]
        {
            let _ = dns_ip;
            windows::enable_campus_channel(
                zone,
                dns_port,
                ferry_ip,
                http_target_port,
                https_target_port,
                ca_cert_path,
                bridge_exe,
                owner_pid,
                &token_path,
                allow_gui_prompt,
            )
            .map(|()| Vec::new())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (
                dns_ip,
                dns_port,
                ferry_ip,
                http_target_port,
                https_target_port,
                ca_cert_path,
                bridge_exe,
                allow_gui_prompt,
            );
            Err(CharonError::PlatformDns(
                "当前操作系统暂未实现一键校园通道安装".into(),
            ))
        }
    };

    match res {
        Ok(services) => {
            st.phase = ConfigPhase::Active;
            st.bypass_services = services;
            let _ = state::save_state(&st);
            Ok(token_path)
        }
        Err(err) => {
            let _ = fs::remove_file(&token_path);
            state::remove_state();
            Err(err)
        }
    }
}

/// 幂等清理 Charon 托管的局部 Split DNS、系统代理绕过与免端口回环别名
pub fn cleanup_split_dns(zone: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    validate_zone_name(zone)?;

    let saved = state::load_state();
    let saved_services = saved
        .as_ref()
        .map(|s| s.bypass_services.clone())
        .unwrap_or_default();
    let saved_ferry_ip = saved
        .as_ref()
        .and_then(|s| s.ferry_ip.parse::<Ipv4Addr>().ok());
    let had_bridge = saved.as_ref().is_none_or(|s| s.port80_bridge);

    if let Some(mut st) = saved {
        let _ = fs::remove_file(state::bridge_token_path(st.owner_pid));
        st.phase = ConfigPhase::Cleaning;
        let _ = state::save_state(&st);
    }
    let _ = fs::remove_file(state::bridge_token_path(std::process::id()));

    let res = {
        #[cfg(target_os = "macos")]
        {
            macos::cleanup(
                zone,
                &saved_services,
                saved_ferry_ip,
                had_bridge,
                allow_gui_prompt,
            )
        }
        #[cfg(target_os = "linux")]
        {
            let _ = (saved_services, saved_ferry_ip, had_bridge);
            linux::cleanup(zone, allow_gui_prompt)
        }
        #[cfg(target_os = "windows")]
        {
            let _ = (saved_services, had_bridge);
            windows::cleanup(zone, saved_ferry_ip, allow_gui_prompt)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (saved_services, saved_ferry_ip, had_bridge, allow_gui_prompt);
            Ok(())
        }
    };

    if res.is_ok() {
        state::remove_state();
    }
    res
}

/// 仅停止免端口桥接进程（删除用户态保活标记即可让桥接进程在 500ms 内自退，无需管理员密码）
pub fn stop_port_bridge_silently() {
    let _ = fs::remove_file(state::bridge_token_path(std::process::id()));
}

/// 在校园通道开启期间守护系统代理绕过列表：
/// 防止第三方代理软件（如 Clash Verge）在 `ifconfig lo0 alias`、切换 Wi-Fi 或开关系统代理时把 `hub.xjtu.cn` 从绕过列表冲掉。
/// 内置防打架退避：若 60 秒内被外部代理软件连续覆写超过 4 次，则自动降频至 30 秒并写日志提醒。
pub fn spawn_proxy_bypass_guard(
    zone: String,
    ferry_ip: Ipv4Addr,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    #[cfg(target_os = "macos")]
    {
        tokio::spawn(async move {
            let mut step: u8 = 0;
            let mut recent_repairs: Vec<std::time::Instant> = Vec::new();
            let mut warned_conflict = false;

            loop {
                let wait = if recent_repairs.len() >= 4 {
                    Duration::from_secs(30)
                } else {
                    match step {
                        0 => Duration::from_secs(1),
                        1 => Duration::from_secs(2),
                        _ => Duration::from_secs(5),
                    }
                };
                step = step.saturating_add(1);

                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(wait) => {
                        if *shutdown.borrow() {
                            break;
                        }
                        let z = zone.clone();
                        let repaired = tokio::task::spawn_blocking(move || {
                            macos::ensure_proxy_bypass_if_missing(&z, ferry_ip)
                        })
                        .await
                        .unwrap_or(false);

                        let now = std::time::Instant::now();
                        recent_repairs.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                        if repaired {
                            recent_repairs.push(now);
                            if recent_repairs.len() >= 4 && !warned_conflict {
                                warned_conflict = true;
                                state::append_log(
                                    "WARN",
                                    &format!(
                                        "系统代理绕过在 60 秒内被外部代理软件多次重置（可能开启了代理守卫），已降频至 30 秒；建议在代理软件忽略列表中手动添加 {zone} 与 *.{zone}"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (zone, ferry_ip, &mut shutdown);
    }
}

pub fn autostart_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::autostart_enabled()
    }
    #[cfg(target_os = "linux")]
    {
        linux::autostart_enabled()
    }
    #[cfg(target_os = "windows")]
    {
        windows::autostart_enabled()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    #[cfg(target_os = "macos")]
    {
        macos::set_autostart(enabled, exe_path)
    }
    #[cfg(target_os = "linux")]
    {
        linux::set_autostart(enabled, exe_path)
    }
    #[cfg(target_os = "windows")]
    {
        windows::set_autostart(enabled, exe_path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (enabled, exe_path);
        Err(CharonError::PlatformDns("当前平台暂未实现开机自启动".into()))
    }
}

/// 若进程以 `--internal-port-bridge` 启动，直接运行受控回环转发桥并返回 `Ok(true)`
pub fn maybe_run_internal_port_bridge_from_args() -> Result<bool, CharonError> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--internal-port-bridge") {
        return Ok(false);
    }
    if args.len() < 6 {
        return Err(CharonError::PlatformDns(
            "usage: --internal-port-bridge <tcp_listen> <tcp_target> <owner_pid> <token_path> [--tcp <listen> <target>] [--udp <listen> <target>]"
                .into(),
        ));
    }

    let listen: SocketAddr = args[2]
        .parse()
        .map_err(|e| CharonError::PlatformDns(format!("无效 TCP 监听地址: {e}")))?;
    let target: SocketAddr = args[3]
        .parse()
        .map_err(|e| CharonError::PlatformDns(format!("无效 TCP 目标地址: {e}")))?;
    let owner_pid: u32 = args[4]
        .parse()
        .map_err(|e| CharonError::PlatformDns(format!("无效 owner_pid: {e}")))?;
    let token_path = PathBuf::from(&args[5]);

    let mut tcp_bridges = vec![(listen, target)];
    let mut udp_bridge = None;

    let mut idx = 6usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--tcp" if idx + 2 < args.len() => {
                let l: SocketAddr = args[idx + 1]
                    .parse()
                    .map_err(|e| CharonError::PlatformDns(format!("无效额外 TCP 监听地址: {e}")))?;
                let t: SocketAddr = args[idx + 2]
                    .parse()
                    .map_err(|e| CharonError::PlatformDns(format!("无效额外 TCP 目标地址: {e}")))?;
                tcp_bridges.push((l, t));
                idx += 3;
            }
            "--udp" if idx + 2 < args.len() => {
                let u_listen: SocketAddr = args[idx + 1]
                    .parse()
                    .map_err(|e| CharonError::PlatformDns(format!("无效 UDP 监听地址: {e}")))?;
                let u_target: SocketAddr = args[idx + 2]
                    .parse()
                    .map_err(|e| CharonError::PlatformDns(format!("无效 UDP 目标地址: {e}")))?;
                udp_bridge = Some((u_listen, u_target));
                idx += 3;
            }
            other => {
                return Err(CharonError::PlatformDns(format!(
                    "无法识别的桥接参数: {other}"
                )));
            }
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CharonError::PlatformDns(format!("创建桥接运行时失败: {e}")))?;

    rt.block_on(run_internal_port_bridge(
        tcp_bridges,
        owner_pid,
        token_path,
        udp_bridge,
    ))?;
    Ok(true)
}

/// 轻量级单线程回环转发桥（支持 TCP 80 / TCP 443 -> 本地摆渡端口，及可选 UDP 53 -> 本地私有 DNS；含父进程看门狗）
pub async fn run_internal_port_bridge(
    tcp_bridges: Vec<(SocketAddr, SocketAddr)>,
    owner_pid: u32,
    token_path: PathBuf,
    udp_bridge: Option<(SocketAddr, SocketAddr)>,
) -> Result<(), CharonError> {
    for (listen, target) in &tcp_bridges {
        if !listen.ip().is_loopback() || !target.ip().is_loopback() {
            return Err(CharonError::PlatformDns(
                "安全拒绝：TCP 端口桥接仅允许绑定与转发到回环地址".into(),
            ));
        }
    }
    if let Some((ul, ut)) = udp_bridge
        && (!ul.ip().is_loopback() || !ut.ip().is_loopback())
    {
        return Err(CharonError::PlatformDns(
            "安全拒绝：UDP 端口桥接仅允许绑定与转发到回环地址".into(),
        ));
    }

    let mut bound_any = false;
    for (listen, target) in tcp_bridges {
        match TcpListener::bind(listen).await {
            Ok(listener) => {
                bound_any = true;
                state::append_log(
                    "INFO",
                    &format!("TCP 端口桥接已监听 {listen} -> {target} (owner_pid={owner_pid})"),
                );
                tokio::spawn(async move {
                    loop {
                        let Ok((mut inbound, _)) = listener.accept().await else {
                            break;
                        };
                        tokio::spawn(async move {
                            if let Ok(mut outbound) = TcpStream::connect(target).await {
                                let _ =
                                    tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                            }
                        });
                    }
                });
            }
            Err(err) => {
                state::append_log(
                    "WARN",
                    &format!("TCP 端口桥接未能绑定 {listen}（可能被本机服务占用）: {err}"),
                );
            }
        }
    }

    if let Some((u_listen, u_target)) = udp_bridge {
        match UdpSocket::bind(u_listen).await {
            Ok(sock) => {
                bound_any = true;
                state::append_log(
                    "INFO",
                    &format!("UDP DNS 桥接已监听 {u_listen} -> {u_target}"),
                );
                let sock = Arc::new(sock);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        let Ok((len, peer)) = sock.recv_from(&mut buf).await else {
                            continue;
                        };
                        let payload = buf[..len].to_vec();
                        let sock_reply = sock.clone();
                        tokio::spawn(async move {
                            if let Ok(up) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await
                                && up.send_to(&payload, u_target).await.is_ok()
                            {
                                let mut rbuf = [0u8; 4096];
                                if let Ok(Ok((rlen, _))) = tokio::time::timeout(
                                    Duration::from_secs(3),
                                    up.recv_from(&mut rbuf),
                                )
                                .await
                                {
                                    let _ = sock_reply.send_to(&rbuf[..rlen], peer).await;
                                }
                            }
                        });
                    }
                });
            }
            Err(err) => {
                state::append_log("ERROR", &format!("UDP DNS 桥接绑定 {u_listen} 失败: {err}"));
            }
        }
    }

    if !bound_any {
        return Err(CharonError::PlatformDns("未能绑定任何桥接端口".into()));
    }

    let mut check_tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        check_tick.tick().await;
        if !token_path.exists() || !is_pid_alive(owner_pid) {
            break;
        }
    }
    Ok(())
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .ok()
            .is_some_and(|o| {
                let out = String::from_utf8_lossy(&o.stdout);
                out.contains(&format!(",\"{pid}\","))
            })
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = pid;
        true
    }
}

fn current_backend_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos-resolver"
    }
    #[cfg(target_os = "linux")]
    {
        "linux-systemd-resolved"
    }
    #[cfg(target_os = "windows")]
    {
        "windows-nrpt"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        "unsupported"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_zone_names_strictly() {
        assert!(validate_zone_name("hub.xjtu.cn").is_ok());
        assert!(validate_zone_name("hub.olympus.test").is_ok());
        assert!(validate_zone_name("../etc/passwd").is_err());
        assert!(validate_zone_name("hub;rm -rf /").is_err());
        assert!(validate_zone_name("localhost").is_err());
    }
}
