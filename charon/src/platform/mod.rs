#[cfg(target_os = "macos")]
mod macos;
pub mod state;

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};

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
    #[cfg(not(target_os = "macos"))]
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
    #[cfg(not(target_os = "macos"))]
    {
        Ok(SplitDnsStatus {
            backend: "unsupported".to_string(),
            zone: zone.to_string(),
            installed: false,
            managed_by_charon: false,
            detail: "当前平台暂未实现自动 Split DNS，请先手动测试本地 UDP DNS".to_string(),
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

    let res = {
        #[cfg(target_os = "macos")]
        {
            macos::install(zone, ip, port, allow_gui_prompt)
        }
        #[cfg(not(target_os = "macos"))]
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

/// 一键开启「校园通道」：局部 Split DNS + 系统代理绕过 + 免端口 80 转发桥
#[allow(clippy::too_many_arguments)]
pub fn enable_campus_channel(
    zone: &str,
    dns_ip: Ipv4Addr,
    dns_port: u16,
    ferry_ip: Ipv4Addr,
    http_target_port: u16,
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

    let res = {
        #[cfg(target_os = "macos")]
        {
            macos::enable_campus_channel(
                zone,
                dns_ip,
                dns_port,
                ferry_ip,
                http_target_port,
                bridge_exe,
                owner_pid,
                &token_path,
                allow_gui_prompt,
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (
                dns_ip,
                dns_port,
                ferry_ip,
                http_target_port,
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
        #[cfg(not(target_os = "macos"))]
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

/// 仅停止免端口 80 桥接进程（删除用户态保活标记即可让桥接进程在 500ms 内自退，无需管理员密码）
pub fn stop_port_bridge_silently() {
    let _ = fs::remove_file(state::bridge_token_path(std::process::id()));
}

pub fn autostart_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::autostart_enabled()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), CharonError> {
    #[cfg(target_os = "macos")]
    {
        macos::set_autostart(enabled, exe_path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (enabled, exe_path);
        Err(CharonError::PlatformDns("当前平台暂未实现开机自启动".into()))
    }
}

/// 轻量级单线程回环 80 -> 本地摆渡端口转发桥（含父进程与保活标记看门狗，异常退出自动回收）
pub async fn run_internal_port_bridge(
    listen: SocketAddr,
    target: SocketAddr,
    owner_pid: u32,
    token_path: PathBuf,
) -> Result<(), CharonError> {
    if !listen.ip().is_loopback() || !target.ip().is_loopback() {
        return Err(CharonError::PlatformDns(
            "安全拒绝：端口桥接仅允许绑定与转发到回环地址".into(),
        ));
    }

    let listener = TcpListener::bind(listen).await.map_err(|e| {
        state::append_log("ERROR", &format!("端口桥接绑定 {listen} 失败: {e}"));
        CharonError::PlatformDns(format!("绑定 {listen} 失败: {e}"))
    })?;
    state::append_log(
        "INFO",
        &format!("端口桥接已监听 {listen} -> {target} (owner_pid={owner_pid})"),
    );

    let mut check_tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = check_tick.tick() => {
                if !token_path.exists() || !is_pid_alive(owner_pid) {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((mut inbound, _)) = accepted else {
                    continue;
                };
                tokio::spawn(async move {
                    if let Ok(mut outbound) = TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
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
    #[cfg(not(unix))]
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
    #[cfg(not(target_os = "macos"))]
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
