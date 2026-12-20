//! 只运行只读命令或已知会在参数解析阶段退出的命令。
use std::process::Command;

#[test]
fn bypass_requires_explicit_system_integration() {
    let output = Command::new(env!("CARGO_BIN_EXE_charon"))
        .args(["daemon", "--manage-bypass", "--listen", "invalid"])
        .env_remove("CHARON_USERNAME")
        .env_remove("CHARON_PASSWORD")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--manage-channel"));
}

#[cfg(target_os = "macos")]
#[test]
fn preflight_does_not_change_pending_record_or_create_lock() {
    let root = std::env::temp_dir().join(format!("charon-preflight-{}", rand::random::<u64>()));
    let dir = root.join(".local/state/xjtu-olympus");
    std::fs::create_dir_all(&dir).unwrap();
    let state = dir.join("charon-dns-state.json");
    std::fs::write(&state, b"broken").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_charon"))
        .env("HOME", &root)
        .args([
            "--config",
            "/dev/null",
            "--zone",
            "demo.test",
            "dns",
            "preflight",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("state.pending"));
    assert_eq!(std::fs::read(state).unwrap(), b"broken");
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    std::fs::remove_dir_all(root).unwrap();
}
