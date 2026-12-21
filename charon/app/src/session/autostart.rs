//! Login registration for the current user. No service is started on enable.
use std::{env, io};

pub fn enabled() -> io::Result<bool> {
    change(None)
}

pub fn set_enabled(enabled: bool) -> io::Result<()> {
    change(Some(enabled)).map(|_| ())
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "自启动项已指向其他程序或已被修改，保留原配置",
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
use unix::change;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix {
    use super::*;
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
    };
    const ID: &str = "cn.xjtu.hub.charon.desktop";

    fn home() -> io::Result<PathBuf> {
        env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "未找到用户主目录"))
    }

    #[cfg(any(target_os = "macos", test))]
    fn plist(exe: &str) -> String {
        let path = exe
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{ID}</string>
<key>ProgramArguments</key><array><string>{path}</string><string>--autostart</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
        )
    }

    #[cfg(any(target_os = "linux", test))]
    fn desktop(exe: &str) -> String {
        // Exec is unescaped as a desktop string and then as a quoted argument.
        let mut path = String::new();
        for ch in exe.chars() {
            match ch {
                '\\' => path.push_str(r"\\\\"),
                '"' | '`' | '$' => {
                    path.push_str(r"\\");
                    path.push(ch);
                }
                '%' => path.push_str("%%"),
                _ => path.push(ch),
            }
        }
        format!(
            "[Desktop Entry]\nType=Application\nName=Charon\nExec=\"{path}\" --autostart\nTerminal=false\n"
        )
    }

    pub(super) fn change(desired: Option<bool>) -> io::Result<bool> {
        let exe = env::current_exe()?;
        #[cfg(target_os = "macos")]
        if desired == Some(true) {
            crate::mac_install::check(&exe).map_err(io::Error::other)?;
        }
        let path = exe
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "自启动不支持此路径"))?;
        #[cfg(target_os = "macos")]
        let (entry, data) = (
            home()?
                .join("Library/LaunchAgents")
                .join(format!("{ID}.plist")),
            plist(path),
        );
        #[cfg(target_os = "linux")]
        let (entry, data) = {
            let base = match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
                Some(path) if path.is_absolute() => path,
                _ => home()?.join(".config"),
            };
            (
                base.join("autostart").join(format!("{ID}.desktop")),
                desktop(path),
            )
        };
        update(&entry, data.as_bytes(), desired)
    }

    fn update(file: &Path, data: &[u8], desired: Option<bool>) -> io::Result<bool> {
        let present = match fs::symlink_metadata(file) {
            Ok(meta)
                if meta.is_file() && meta.len() == data.len() as u64 && fs::read(file)? == data =>
            {
                true
            }
            Ok(_) => return Err(conflict()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        match (present, desired) {
            (false, Some(true)) => {
                let parent = file.parent().ok_or_else(conflict)?;
                fs::create_dir_all(parent)?;
                // Publish a complete entry without replacing an existing destination.
                let temp = parent.join(format!(".{ID}.{}.tmp", std::process::id()));
                let mut output = fs::File::create_new(&temp)?;
                let result = output
                    .write_all(data)
                    .and_then(|()| output.sync_all())
                    .and_then(|()| fs::hard_link(&temp, file));
                let cleanup = fs::remove_file(&temp);
                result?;
                cleanup?;
                Ok(true)
            }
            (true, Some(false)) => {
                fs::remove_file(file)?;
                Ok(false)
            }
            _ => Ok(present),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn handles_spaces_and_special_characters() {
            assert!(plist("/Users/a b/&<Charon>").contains(
                "<string>/Users/a b/&amp;&lt;Charon&gt;</string><string>--autostart</string>"
            ));
            assert!(
                desktop(r#"/opt/A B/"$%\x"#)
                    .contains(r#"Exec="/opt/A B/\\"\\$%%\\\\x" --autostart"#)
            );
        }

        #[test]
        fn only_changes_our_entry() -> io::Result<()> {
            let dir = env::temp_dir().join(format!("charon-autostart-{}", std::process::id()));
            fs::create_dir(&dir)?;
            let file = dir.join("test entry");
            let data = b"ours";
            assert!(!update(&file, data, None)?);
            for enabled in [true, true, false, false] {
                assert_eq!(update(&file, data, Some(enabled))?, enabled);
                assert_eq!(update(&file, data, None)?, enabled);
            }
            fs::write(&file, b"other")?;
            for enabled in [true, false] {
                assert_eq!(
                    update(&file, data, Some(enabled)).unwrap_err().kind(),
                    io::ErrorKind::AlreadyExists
                );
            }
            assert_eq!(fs::read(&file)?, b"other");
            fs::remove_file(&file)?;
            std::os::unix::fs::symlink(dir.join("missing"), &file)?;
            assert!(update(&file, data, Some(false)).is_err());
            assert!(file.is_symlink());
            fs::remove_file(file)?;
            fs::remove_dir(dir)
        }
    }
}

#[cfg(windows)]
fn change(desired: Option<bool>) -> io::Result<bool> {
    use std::{os::windows::process::CommandExt, process::Command};
    // Keep the executable path outside the script, including for non-ASCII paths.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$name = 'cn.xjtu.hub.charon.desktop'
$path = 'Software\Microsoft\Windows\CurrentVersion\Run'
$value = [string][char]34 + $env:CHARON_EXE + [char]34 + ' --autostart'
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($path, ($env:CHARON_MODE -ne 'read'))
if (!$key -and $env:CHARON_MODE -eq 'enable') {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($path)
}
if (!$key) { exit 0 }
if ($key.GetValueNames() -contains $name) {
    if ($key.GetValueKind($name) -ne 'String' -or $key.GetValue($name) -cne $value) { exit 20 }
    if ($env:CHARON_MODE -eq 'disable') { $key.DeleteValue($name); exit 0 }
    exit 10
}
if ($env:CHARON_MODE -eq 'enable') { $key.SetValue($name, $value); exit 10 }
exit 0
"#;
    let mode = match desired {
        Some(true) => "enable",
        Some(false) => "disable",
        None => "read",
    };
    let root =
        env::var_os("SystemRoot").ok_or_else(|| io::Error::other("找不到 Windows 系统目录"))?;
    let output = Command::new(
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
    .env("CHARON_EXE", env::current_exe()?)
    .env("CHARON_MODE", mode)
    .creation_flags(0x08000000)
    .output()?;
    match output.status.code() {
        Some(0) => Ok(false),
        Some(10) => Ok(true),
        Some(20) => Err(conflict()),
        _ => Err(io::Error::other("无法访问当前用户的自启动注册表项")),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn change(_: Option<bool>) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前系统不支持自启动",
    ))
}
