//! Never persist or replace a Gatekeeper-translocated or read-only copy.
use rustix::fs::{StatVfsMountFlags, statvfs};
use std::path::Path;

const MOVE: &str = "Charon 正从 macOS 临时目录或只读磁盘运行。请退出后用访达将 Charon 拖入「应用程序」，再从那里打开。";
const UNKNOWN: &str = "无法确认 Charon 安装位置，请从「应用程序」中打开。";

pub fn check(exe: &Path) -> Result<(), &'static str> {
    if exe
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Err(MOVE);
    }
    if statvfs(exe)
        .map_err(|_| UNKNOWN)?
        .f_flag
        .contains(StatVfsMountFlags::RDONLY)
    {
        return Err(MOVE);
    }
    Ok(())
}

pub fn before_update() -> Result<(), &'static str> {
    let exe = std::env::current_exe().map_err(|_| UNKNOWN)?;
    check(&exe)?;
    let bundle = exe.ancestors().nth(3).ok_or(UNKNOWN)?;
    if bundle.extension().is_none_or(|ext| ext != "app")
        || exe.parent() != Some(bundle.join("Contents/MacOS").as_path())
    {
        return Err(UNKNOWN);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_gatekeeper_path_is_never_an_install_target() {
        assert_eq!(
            check(Path::new(
                "/private/var/folders/test/T/AppTranslocation/id/d/Charon.app/Contents/MacOS/charon-desktop"
            )),
            Err(MOVE)
        );
        assert_eq!(check(Path::new("/does-not-exist/Charon.app")), Err(UNKNOWN));
        assert_eq!(check(&std::env::current_exe().unwrap()), Ok(()));
        assert_eq!(before_update(), Err(UNKNOWN));
    }
}
