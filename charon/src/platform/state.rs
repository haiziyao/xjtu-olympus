use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigPhase {
    Applying,
    Active,
    Cleaning,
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
    pub bypass_services: Vec<String>,
    #[serde(default)]
    pub port80_bridge: bool,
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(".local").join("state").join("xjtu-olympus")
}

pub fn state_file_path() -> PathBuf {
    state_dir().join("charon-dns-state.json")
}

pub fn bridge_token_path(owner_pid: u32) -> PathBuf {
    state_dir().join(format!("charon-bridge-{owner_pid}.alive"))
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
