#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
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
        || zone.split('.').any(|label| {
            label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
        })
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

// 锁仅覆盖一次安装或清理。成功后的持续占用由持久状态记录保护。
fn operation_lock(dir: &Path) -> Result<fs::File, CharonError> {
    fs::create_dir_all(dir).map_err(state_error)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("charon-network.lock"))
        .map_err(state_error)?;
    file.try_lock().map_err(|e| {
        CharonError::PlatformDns(format!("无法独占网络配置操作，停止本次请求: {e}"))
    })?;
    Ok(file)
}

fn state_error(e: std::io::Error) -> CharonError {
    CharonError::PlatformDns(format!("无法读写系统接入记录: {e}"))
}

fn begin_install(zone: &str) -> Result<fs::File, CharonError> {
    validate_zone_name(zone)?;
    let lock = operation_lock(&state::state_dir())?;
    let report = crate::preflight::inspect(zone)?;
    report.ensure_allowed()?;
    for finding in report.findings {
        tracing::warn!(code = finding.code, "{}", finding.message);
    }
    Ok(lock)
}

/// 仅安装局部 DNS。默认不修改系统代理绕过列表。
pub fn install_split_dns(
    zone: &str,
    ip: Ipv4Addr,
    port: u16,
    allow_gui_prompt: bool,
) -> Result<(), CharonError> {
    if !ip.is_loopback() || port == 0 {
        return Err(CharonError::PlatformDns(
            "私有 DNS 要求回环地址和有效端口".into(),
        ));
    }
    #[cfg(target_os = "windows")]
    if port != 53 {
        return Err(CharonError::PlatformDns(
            "Windows NRPT 不支持自定义端口，请使用 53 端口或托管通道".into(),
        ));
    }
    let _lock = begin_install(zone)?;

    let mut st = DnsPlatformState {
        schema_version: 3,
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
    state::save_state(&st).map_err(state_error)?;

    let res: Result<Vec<state::BypassChange>, CharonError> = {
        #[cfg(target_os = "macos")]
        {
            macos::install(zone, ip, port, allow_gui_prompt, false)
        }
        #[cfg(target_os = "linux")]
        {
            linux::install(zone, ip, port, allow_gui_prompt).map(|()| Vec::new())
        }
        #[cfg(target_os = "windows")]
        {
            windows::install(zone, ip, port, allow_gui_prompt, false).map(|()| Vec::new())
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
            state::save_state(&st).map_err(state_error)?;
            Ok(())
        }
        Err(err) => install_failed(err),
    }
}

/// 开启系统接入，默认保留用户的系统代理配置。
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
    enable_campus_channel_with_options(
        zone,
        dns_ip,
        dns_port,
        ferry_ip,
        http_target_port,
        https_target_port,
        ca_cert_path,
        bridge_exe,
        ChannelOptions {
            allow_gui_prompt,
            manage_bypass: false,
        },
    )
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChannelOptions {
    pub allow_gui_prompt: bool,
    /// 仅在调用方明确授权后添加本 Zone 的系统代理绕过项。
    pub manage_bypass: bool,
}

/// 开启托管通道。使用默认选项时不弹授权框，也不修改代理绕过列表。
#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel_with_options(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
    https_target_port: Option<u16>,
    ca_cert_path: Option<&Path>,
    bridge_exe: &Path,
    options: ChannelOptions,
) -> Result<PathBuf, CharonError> {
    let allow_gui_prompt = options.allow_gui_prompt;
    if !dns_ip.is_loopback()
        || !ferry_ip.is_loopback()
        || dns_port == 0
        || http_target_port == 0
        || https_target_port == Some(0)
    {
        return Err(CharonError::PlatformDns(
            "系统接入要求回环地址和有效端口".into(),
        ));
    }
    let _lock = begin_install(zone)?;

    let owner_pid = std::process::id();
    let token_path = state::bridge_token_path(owner_pid);
    fs::write(&token_path, format!("{owner_pid}\n"))
        .map_err(|e| CharonError::PlatformDns(format!("写入桥接保活标记失败: {e}")))?;

    let mut st = DnsPlatformState {
        schema_version: 3,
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
    if let Err(e) = state::save_state(&st) {
        let _ = fs::remove_file(&token_path);
        return Err(state_error(e));
    }

    let res: Result<Vec<state::BypassChange>, CharonError> = {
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
                options.manage_bypass,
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
                options.manage_bypass,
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
            if let Err(e) = state::save_state(&st) {
                let _ = fs::remove_file(&token_path);
                return Err(state_error(e));
            }
            Ok(token_path)
        }
        Err(err) => {
            let _ = fs::remove_file(&token_path);
            install_failed(err)
        }
    }
}

// 仅在明确未获授权、没有执行系统写入时撤销预留记录。未知失败保留 Applying。
fn install_failed<T>(err: CharonError) -> Result<T, CharonError> {
    if matches!(err, CharonError::AuthorizationDenied) {
        fs::remove_file(state::state_file_path()).map_err(state_error)?;
    }
    Err(err)
}

fn owned_state(bytes: &[u8], zone: &str) -> Result<DnsPlatformState, CharonError> {
    let st: DnsPlatformState = serde_json::from_slice(bytes)
        .map_err(|_| CharonError::PlatformDns("接入记录无法解析，已停止清理".into()))?;
    if st.zone != zone
        || st.backend != current_backend_name()
        || !matches!(st.schema_version, 2 | 3)
    {
        return Err(CharonError::PlatformDns(
            "接入记录与当前域名、平台或版本不匹配，已停止清理".into(),
        ));
    }
    Ok(st)
}

/// 幂等清理 Charon 托管的局部 Split DNS、系统代理绕过与免端口回环别名
pub fn cleanup_split_dns(zone: &str, allow_gui_prompt: bool) -> Result<(), CharonError> {
    validate_zone_name(zone)?;

    let _lock = operation_lock(&state::state_dir())?;
    let mut st = match fs::read(state::state_file_path()) {
        Ok(bytes) => owned_state(&bytes, zone)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(state_error(e)),
    };
    let saved_ferry_ip = st
        .ferry_ip
        .parse::<Ipv4Addr>()
        .ok()
        .filter(Ipv4Addr::is_loopback);
    let had_bridge = st.port80_bridge && saved_ferry_ip.is_some();
    st.phase = ConfigPhase::Cleaning;
    state::save_state(&st).map_err(state_error)?;
    let saved_services = st.bypass_services;
    let _ = fs::remove_file(state::bridge_token_path(st.owner_pid));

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
        fs::remove_file(state::state_file_path()).map_err(state_error)?;
    }
    res
}

/// 仅停止免端口桥接进程（删除用户态保活标记即可让桥接进程在 500ms 内自退，无需管理员密码）
pub fn stop_port_bridge_silently() {
    let _ = fs::remove_file(state::bridge_token_path(std::process::id()));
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
        Err(CharonError::PlatformDns(
            "当前平台暂未实现开机自启动".into(),
        ))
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
                                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound)
                                    .await;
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
        use std::os::windows::process::CommandExt;
        // 桥接进程每 500ms 检查一次，不能为每次 tasklist 查询分配控制台。
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("tasklist")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .is_ok_and(|o| o.status.success() && tasklist_has_pid(&o.stdout, pid))
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = pid;
        true
    }
}

#[cfg(any(target_os = "windows", test))]
fn tasklist_has_pid(stdout: &[u8], pid: u32) -> bool {
    // /FO CSV 的第二列才是 PID，后面的会话编号也可能恰好相同。
    let expected = pid.to_string();
    String::from_utf8_lossy(stdout).lines().any(|row| {
        let Some(fields) = row.trim().strip_prefix('"') else {
            return false;
        };
        let mut fields = fields.split("\",\"");
        matches!(fields.next(), Some(name) if !name.is_empty())
            && fields.next() == Some(expected.as_str())
            && fields.next().is_some()
    })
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
    fn tasklist_matches_only_the_exact_pid_column() {
        let csv = b"\"charon,gui.exe\",\"1234\",\"Console\",\"1\",\"12,345 K\"\r\n";
        assert!(tasklist_has_pid(csv, 1234));
        assert!(!tasklist_has_pid(csv, 123));
        assert!(!tasklist_has_pid(csv, 1));
        assert!(!tasklist_has_pid(b"INFO: No tasks are running.", 1234));
        assert!(!tasklist_has_pid(b"", 1234));
    }

    #[test]
    fn validates_zone_names_strictly() {
        assert!(validate_zone_name("hub.xjtu.cn").is_ok());
        assert!(validate_zone_name("hub.olympus.test").is_ok());
        assert!(validate_zone_name("../etc/passwd").is_err());
        assert!(validate_zone_name("hub;rm -rf /").is_err());
        assert!(validate_zone_name("localhost").is_err());
    }
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    #[test]
    fn concurrent_operation_stops_before_platform_access() {
        let dir = std::env::temp_dir().join(format!(
            "charon-lock-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let first = operation_lock(&dir).unwrap();
        assert!(operation_lock(&dir).is_err());
        drop(first);
        drop(operation_lock(&dir).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleanup_requires_matching_record() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version":3,"zone":"lab.test","owner_pid":10,"backend":current_backend_name(),
            "listen_ip":"127.0.0.1","listen_port":15353,"phase":"applying"
        }))
        .unwrap();
        assert!(owned_state(&bytes, "lab.test").is_ok());
        assert!(owned_state(&bytes, "other.test").is_err());
        assert!(owned_state(b"invalid", "lab.test").is_err());
    }
}
