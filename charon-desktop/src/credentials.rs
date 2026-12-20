//! One local, plaintext file per OS user. No system credential store or CLI profile.
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

type Result<T> = std::result::Result<T, &'static str>;
const IO: &str = "无法访问 charon-account.toml，请检查文件权限";
const INVALID: &str = "本地账号配置无效，请检查 charon-account.toml";
const MAX: u64 = 65536;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    First,
    Off,
    Remember,
    Automatic,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    remember: bool,
    #[serde(default)]
    automatic: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    password: String,
}
impl Drop for Profile {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}
impl Profile {
    fn valid(&self) -> bool {
        if self.remember {
            !self.username.trim().is_empty()
                && !self.username.contains(['\n', '\r'])
                && !self.password.is_empty()
        } else {
            !self.automatic && self.username.is_empty() && self.password.is_empty()
        }
    }
}
fn path() -> Result<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".config/xjtu-olympus/charon-account.toml"))
        .ok_or(IO)
}
fn inspect(path: &Path) -> Result<bool> {
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(IO),
    };
    if !m.is_file() || m.len() > MAX {
        return Err(INVALID);
    }
    #[cfg(unix)]
    if m.nlink() != 1 || m.mode() & 0o077 != 0 {
        return Err("账号文件需独立存放，权限为 0600");
    }
    Ok(true)
}
fn read(path: &Path) -> Result<Option<Profile>> {
    if !inspect(path)? {
        return Ok(None);
    }
    let mut raw = Zeroizing::new(String::new());
    fs::File::open(path)
        .and_then(|file| file.take(MAX + 1).read_to_string(&mut raw))
        .map_err(|_| IO)?;
    let p: Profile = toml::from_str(&raw).map_err(|_| INVALID)?;
    if !p.valid() {
        return Err(INVALID);
    }
    Ok(Some(p))
}
fn write(path: &Path, p: &Profile) -> Result<()> {
    if !p.valid() {
        return Err(INVALID);
    }
    let raw = Zeroizing::new(toml::to_string(p).map_err(|_| INVALID)?);
    if raw.len() as u64 > MAX {
        return Err(INVALID);
    }
    let dir = path.parent().ok_or(IO)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir).map_err(|_| IO)?;
    if !dir.symlink_metadata().map_err(|_| IO)?.is_dir() {
        return Err(IO);
    }
    inspect(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| IO)?;
    #[cfg(unix)]
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| IO)?;
    tmp.write_all(raw.as_bytes()).map_err(|_| IO)?;
    tmp.as_file().sync_all().map_err(|_| IO)?;
    tmp.persist(path).map_err(|_| IO)?;
    Ok(())
}
pub fn try_mode() -> Result<Mode> {
    Ok(match read(&path()?)? {
        None => Mode::First,
        Some(p) if !p.remember => Mode::Off,
        Some(p) if p.automatic => Mode::Automatic,
        Some(_) => Mode::Remember,
    })
}
pub fn mode() -> Mode {
    try_mode().unwrap_or(Mode::Off)
}
pub fn load() -> Result<(String, String)> {
    let mut p = read(&path()?)?
        .filter(|p| p.remember)
        .ok_or("请先保存登录凭据")?;
    Ok((
        std::mem::take(&mut p.username),
        std::mem::take(&mut p.password),
    ))
}
pub fn save(name: &str, password: &str, automatic: bool) -> Result<()> {
    write(
        &path()?,
        &Profile {
            username: name.trim().to_owned(),
            password: password.to_owned(),
            remember: true,
            automatic,
        },
    )
}
pub fn automatic(enabled: bool) -> Result<()> {
    let path = path()?;
    let mut p = read(&path)?
        .filter(|p| p.remember)
        .ok_or("请先保存账号和密码")?;
    p.automatic = enabled;
    write(&path, &p)
}
fn remove(path: &Path, logout: bool) -> Result<()> {
    if logout {
        if inspect(path)? {
            fs::remove_file(path).map_err(|_| IO)?;
        }
        Ok(())
    } else {
        write(path, &Profile::default())
    }
}
pub fn forget(logout: bool) -> Result<()> {
    remove(&path()?, logout)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_roundtrip_and_forget() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("charon-account.toml");
        assert!(read(&file).unwrap().is_none());
        let mut p = Profile {
            username: "example".into(),
            password: " 中\n\"ab#\\ ".into(),
            automatic: false,
            remember: true,
        };
        write(&file, &p).unwrap();
        assert_eq!(read(&file).unwrap().unwrap().password, p.password);
        #[cfg(unix)]
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        p.automatic = true;
        write(&file, &p).unwrap();
        assert!(read(&file).unwrap().unwrap().automatic);
        remove(&file, false).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        assert!(!raw.contains("password") && !raw.contains("username"));
        remove(&file, true).unwrap();
        assert!(!file.exists());
    }
    #[cfg(unix)]
    #[test]
    fn refuses_links_and_shared_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("account");
        let other = dir.path().join("other");
        fs::write(&other, "unrelated").unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        assert!(remove(&file, false).is_err());
        assert!(remove(&file, true).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "unrelated");
        fs::set_permissions(&other, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&other).is_err());
    }
}
