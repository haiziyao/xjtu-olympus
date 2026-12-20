//! Single-writer JSONL archive in a dedicated application-owned directory.
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const MAX_LINE: usize = 64 * 1024;
const MAX_BACKUPS: usize = 128;

pub struct Archive {
    dir: PathBuf,
    max_bytes: u64,
    backups: usize,
}

impl Archive {
    /// Attach to a directory without creating it or changing permissions.
    pub(crate) fn existing(
        dir: PathBuf,
        max_bytes: u64,
        backups: usize,
    ) -> io::Result<Option<Self>> {
        let archive = Self {
            dir,
            max_bytes,
            backups,
        };
        match archive.check_dir() {
            Ok(()) => Ok(Some(archive)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Each file holds at most max_bytes including line terminators.
    /// backups counts generations in addition to the active file.
    pub fn open(dir: PathBuf, max_bytes: u64, backups: usize) -> io::Result<Self> {
        if max_bytes < 2 || backups > MAX_BACKUPS || dir.file_name().is_none() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid archive settings",
            ));
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&dir)?;
        let archive = Self {
            dir,
            max_bytes,
            backups,
        };
        archive.check_dir()?;
        #[cfg(unix)]
        fs::set_permissions(&archive.dir, fs::Permissions::from_mode(0o700))?;
        // Check existing generations before accepting entries or changing names.
        for i in 0..=backups {
            let path = archive.path(i);
            if regular(&path)? {
                let file = open_file(&path, false)?;
                #[cfg(unix)]
                secure_mode(&file)?;
                drop(file);
            }
        }
        Ok(archive)
    }

    fn check_dir(&self) -> io::Result<()> {
        let meta = self.dir.symlink_metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid archive directory",
            ));
        }
        #[cfg(unix)]
        if meta.mode() & 0o1000 != 0 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "shared directory",
            ));
        }
        Ok(())
    }

    fn path(&self, index: usize) -> PathBuf {
        if index == 0 {
            self.dir.join("charon.jsonl")
        } else {
            self.dir.join(format!("charon.{index}.jsonl"))
        }
    }

    pub fn append(&mut self, line: &str) -> io::Result<()> {
        if line.is_empty()
            || line.len() > MAX_LINE
            || line.contains(['\r', '\n'])
            || line.len() as u64 >= self.max_bytes
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid archive line",
            ));
        }
        self.check_dir()?;
        let path = self.path(0);
        let mut file = open_file(&path, true)?;
        let len = file.metadata()?.len();
        let mut record = line.as_bytes().to_vec();
        record.push(b'\n');
        // Keep a partially written record from corrupting the next entry.
        if len != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' || self.max_bytes.saturating_sub(len) < record.len() as u64 {
                drop(file);
                self.rotate()?;
                file = open_file(&path, true)?;
            }
        }
        file.write_all(&record)
    }

    fn rotate(&self) -> io::Result<()> {
        for i in 0..=self.backups {
            regular(&self.path(i))?;
        }
        let oldest = self.path(self.backups);
        if regular(&oldest)? {
            fs::remove_file(oldest)?;
        }
        for i in (0..self.backups).rev() {
            let src = self.path(i);
            if regular(&src)? {
                fs::rename(src, self.path(i + 1))?;
            }
        }
        Ok(())
    }

    /// Removes only the configured files. Unrelated entries are never scanned.
    pub fn clear(&mut self) -> io::Result<()> {
        self.check_dir()?;
        for i in 0..=self.backups {
            let path = self.path(i);
            if regular(&path)? {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Read complete records from newest files first, returning chronological order.
    pub fn read_recent(&self, limit: usize) -> io::Result<Vec<String>> {
        self.check_dir()?;
        let mut lines = Vec::new();
        for i in 0..=self.backups {
            if lines.len() == limit {
                break;
            }
            let path = self.path(i);
            // A generation may disappear while the writer rotates files.
            match open_file(&path, false) {
                Ok(file) => read_tail(file, limit, &mut lines)?,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            }
        }
        lines.reverse();
        Ok(lines)
    }
}

fn validate(meta: &fs::Metadata) -> io::Result<()> {
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "linked archive file",
        ));
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "expected regular archive file",
        ));
    }
    Ok(())
}

fn regular(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => validate(&meta).map(|_| true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn open_file(path: &Path, append: bool) -> io::Result<File> {
    let exists = regular(path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .append(append)
        .create_new(append && !exists);
    #[cfg(unix)]
    options.mode(0o600);
    // O_NOFOLLOW closes the final-component race on macOS and Linux.
    #[cfg(target_vendor = "apple")]
    options.custom_flags(0x100);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    options.custom_flags(0o400000);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    let file = options.open(path)?;
    let meta = file.metadata()?;
    validate(&meta)?;
    #[cfg(unix)]
    if append {
        secure_mode(&file)?;
    }
    Ok(file)
}

#[cfg(unix)]
fn secure_mode(file: &File) -> io::Result<()> {
    if file.metadata()?.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

// Walk backwards in bounded blocks, ignoring an unfinished final line.
fn read_tail(mut file: File, limit: usize, lines: &mut Vec<String>) -> io::Result<()> {
    let mut pos = file.metadata()?.len();
    let mut block = [0; 8192];
    let mut reversed = Vec::new();
    let mut complete = false;
    while pos > 0 {
        let size = pos.min(block.len() as u64) as usize;
        pos -= size as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut block[..size])?;
        for &byte in block[..size].iter().rev() {
            if byte == b'\n' {
                complete = true;
            } else if complete {
                if reversed.len() == MAX_LINE {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "oversized log record",
                    ));
                }
                reversed.push(byte);
                continue;
            }
            if !reversed.is_empty() {
                push_record(&mut reversed, lines)?;
                if lines.len() == limit {
                    return Ok(());
                }
            }
        }
    }
    if !reversed.is_empty() {
        push_record(&mut reversed, lines)?;
    }
    Ok(())
}

fn push_record(reversed: &mut Vec<u8>, lines: &mut Vec<String>) -> io::Result<()> {
    reversed.reverse();
    let value = String::from_utf8(std::mem::take(reversed))
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    lines.push(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "charon-archive-{}-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rotate_reopen_tail_and_clear() -> io::Result<()> {
        let dir = Temp::new();
        let other = dir.0.join("other.jsonl");
        fs::write(&other, "keep")?;
        let mut archive = Archive::open(dir.0.clone(), 4, 2)?;
        for n in 1..=9 {
            archive.append(&n.to_string())?;
        }
        let mut archive = Archive::open(dir.0.clone(), 4, 2)?;
        assert_eq!(archive.read_recent(99)?, ["5", "6", "7", "8", "9"]);
        assert_eq!(archive.read_recent(2)?, ["8", "9"]);
        assert!(archive.read_recent(0)?.is_empty());
        archive.clear()?;
        archive.clear()?;
        assert!(archive.read_recent(99)?.is_empty());
        assert_eq!(fs::read_to_string(other)?, "keep");
        Ok(())
    }

    #[test]
    fn no_backups_and_invalid_input() -> io::Result<()> {
        let dir = Temp::new();
        let mut archive = Archive::open(dir.0.clone(), 4, 0)?;
        archive.append("123")?;
        for line in ["", "1\n2", "1\r2", "1234"] {
            assert!(archive.append(line).is_err());
        }
        archive.append("abc")?;
        assert_eq!(archive.read_recent(usize::MAX)?, ["abc"]);
        assert!(!archive.path(1).exists());
        Ok(())
    }

    #[test]
    fn unicode_across_blocks_and_interrupted_write() -> io::Result<()> {
        let dir = Temp::new();
        let mut archive = Archive::open(dir.0.clone(), 100_000, 2)?;
        let line = "中文".repeat(5000);
        archive.append(&line)?;
        assert!(archive.append(&"a".repeat(MAX_LINE + 1)).is_err());
        open_file(&archive.path(0), true)?.write_all(b"partial")?;
        assert_eq!(archive.read_recent(1)?, [line.as_str()]);
        archive.append("{}")?;
        assert_eq!(archive.read_recent(3)?, [line.as_str(), "{}"]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_modes_and_no_symlinks() -> io::Result<()> {
        let dir = Temp::new();
        let mut archive = Archive::open(dir.0.clone(), 4, 1)?;
        archive.append("123")?;
        assert_eq!(dir.0.metadata()?.mode() & 0o777, 0o700);
        assert_eq!(archive.path(0).metadata()?.mode() & 0o777, 0o600);
        let outside = dir.0.join("unrelated");
        fs::write(&outside, "keep")?;
        std::os::unix::fs::symlink(&outside, archive.path(1))?;
        assert!(archive.append("4").is_err());
        assert!(archive.read_recent(2).is_err());
        assert!(archive.clear().is_err());
        std::os::unix::fs::symlink(&outside, archive.path(0))?;
        assert!(archive.append("5").is_err());
        assert!(Archive::open(dir.0.clone(), 4, 1).is_err());
        assert_eq!(fs::read_to_string(outside)?, "keep");
        Ok(())
    }
}
