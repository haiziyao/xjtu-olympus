use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigPhase {
    Applying,
    Active,
    Cleaning,
}

/// 旧版只保存服务名，无法据此推断哪些规则属于 Charon。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum BypassChange {
    Added {
        service: String,
        entries: Vec<String>,
    },
    Legacy(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsPlatformState {
    pub schema_version: u32,
    pub owner_pid: u32,
    pub backend: String,
    pub zone: String,
    pub listen_ip: String,
    pub listen_port: u16,
    pub phase: ConfigPhase,
    #[serde(default)]
    pub bypass_services: Vec<BypassChange>,
    #[serde(default)]
    pub port80_bridge: bool,
    #[serde(default)]
    pub ferry_ip: String,
}

pub fn state_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("xjtu-olympus")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(".local").join("state").join("xjtu-olympus")
    }
}

pub fn state_file_path() -> PathBuf {
    state_dir().join("charon-dns-state.json")
}

pub fn bridge_token_path(owner_pid: u32) -> PathBuf {
    state_dir().join(format!("charon-bridge-{owner_pid}.alive"))
}

pub fn log_file_path() -> PathBuf {
    state_dir().join("charon.log")
}

/// 初始化日志文件（若超过 2MB 则自动截断，保证长期运行不占空间）
pub fn init_log_file() -> PathBuf {
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > 2 * 1024 * 1024
    {
        let _ = fs::write(&path, "");
    } else if !path.exists() {
        let _ = fs::write(&path, "");
    }
    path
}

/// 追加一条结构化日志到 `~/.local/state/xjtu-olympus/charon.log`
pub fn append_log(level: &str, message: &str) {
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{ts}] [{level}] {message}");
    }
}

pub fn save_state(state: &DnsPlatformState) -> std::io::Result<()> {
    let path = state_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)?;
    fs::rename(tmp, path)
}

pub fn load_state() -> Option<DnsPlatformState> {
    let raw = fs::read_to_string(state_file_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn remove_state() {
    let _ = fs::remove_file(state_file_path());
}
