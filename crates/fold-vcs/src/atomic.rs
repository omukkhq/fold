use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FlockOperation, flock};

use crate::platform::sync_dir;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The permission bits of a file that does not exist yet, before the umask removes some.
const NEW_FILE_MODE: u32 = 0o644;

/// The name of the temporary file beside the file `name` that an atomic write fills before it renames it into place: unique for the process and the call, so no two writers share one.
pub(crate) fn temp_name(name: &[u8]) -> Vec<u8> {
    let number = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp = b".save-".to_vec();
    temp.extend_from_slice(name);
    temp.extend_from_slice(format!("-{}-{number}.tmp", std::process::id()).as_bytes());
    temp
}

/// The permission bits an atomic write makes its temporary file with: `0o600` while it replaces a file with the mode `existing`, which it gets only once the bytes are written, so the new content is never readable with wider bits; else [`NEW_FILE_MODE`].
pub(crate) fn temp_mode(existing: Option<u32>) -> u32 {
    if existing.is_some() {
        0o600
    } else {
        NEW_FILE_MODE
    }
}

/// Replaces `path` with `bytes` so a reader sees the old file or the new one and a crash leaves one of them. The bytes go to a new temporary file beside `path`, named for the process and a counter so no two writers share one, are flushed, renamed into place, and the directory entry is flushed. An existing file keeps its permission bits, and its new content is never readable with wider ones; a new one gets `0o644` less the umask, so a strict umask still applies. A failed write removes its temporary file. The parent directory is created when missing.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let dir = dir.unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let existing = fs::metadata(path)
        .ok()
        .map(|meta| meta.permissions().mode() & 0o7777);
    let name = path.file_name().unwrap_or_default();
    let temp: PathBuf = dir.join(OsStr::from_bytes(&temp_name(name.as_bytes())));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(temp_mode(existing))
            .open(&temp)?;
        file.write_all(bytes)?;
        if let Some(mode) = existing {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    sync_dir(dir)
}

/// Replaces `path` with `bytes` in a file of mode `0o600` less the umask, for a secret that no other user may read, so a reader sees the old file or the new one. The bytes go to a temporary file beside `path` that `create_new` makes with that mode, which never opens a link; it is flushed and renamed over whatever entry is at `path`, a symbolic link too, which is replaced and never written through, and the directory entry is flushed. Nothing reads the entry at `path` first. A failure before the rename removes the temporary file and leaves the old entry as it was. The parent directory must exist: a missing one is never made, so the caller decides its mode. A path without a file name is `InvalidInput`.
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path names no file",
        ));
    };
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let dir = dir.unwrap_or_else(|| Path::new("."));
    let temp: PathBuf = dir.join(OsStr::from_bytes(&temp_name(name.as_bytes())));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    sync_dir(dir)
}

/// An exclusive lock on the sibling `<name>.lock` file of a file that more than one process rewrites. The lock is held until the value drops, and the kernel releases it when the process ends. Take it before reading the file and keep it until the rewrite is written, so no rewrite starts from text another rewrite is about to replace.
#[derive(Debug)]
pub struct EditLock {
    _file: File,
}

impl EditLock {
    /// Waits for the lock of `target`, creating the lock file and the parent directory when missing.
    pub fn acquire(target: &Path) -> io::Result<Self> {
        let mut name = target.file_name().unwrap_or_default().to_owned();
        name.push(".lock");
        let lock = target.with_file_name(name);
        if let Some(dir) = lock.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock)?;
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn a_write_replaces_the_file_keeps_its_mode_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        write_atomic(&path, b"one").unwrap();
        assert_eq!(mode(&path), 0o644 & !umask());
        for bits in [0o640, 0o600] {
            fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
            write_atomic(&path, b"two").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"two");
            assert_eq!(mode(&path), bits);
        }
        assert_eq!(fs::read_dir(dir.path().join("sub")).unwrap().count(), 1);
    }

    /// Read from a child shell, which inherits it, because setting the umask to learn it would change it for the other tests of the process.
    fn umask() -> u32 {
        let output = std::process::Command::new("sh")
            .args(["-c", "umask"])
            .output()
            .unwrap();
        u32::from_str_radix(String::from_utf8(output.stdout).unwrap().trim(), 8).unwrap()
    }

    #[test]
    fn a_failed_write_removes_its_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), "x").unwrap();
        assert!(write_atomic(&path, b"x").is_err());
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_private_write_makes_mode_0600_also_over_a_file_with_a_wider_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.json");
        write_atomic_private(&path, b"one").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one");
        assert_eq!(mode(&path), 0o600 & !umask());
        for bits in [0o644, 0o666, 0o604] {
            fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
            write_atomic_private(&path, b"two").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"two");
            assert_eq!(mode(&path), 0o600 & !umask());
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_private_write_replaces_a_link_at_the_path_and_never_writes_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.json");
        let target = dir.path().join("target");
        fs::write(&target, "the target").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        write_atomic_private(&path, b"secret").unwrap();
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(mode(&path), 0o600 & !umask());
        assert_eq!(fs::read(&path).unwrap(), b"secret");
        assert_eq!(fs::read_to_string(&target).unwrap(), "the target");
        assert_eq!(mode(&target), 0o644);

        // A link to a missing file is replaced, and its target is never made.
        let missing = dir.path().join("missing");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&missing, &path).unwrap();
        write_atomic_private(&path, b"secret").unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert!(fs::symlink_metadata(&missing).is_err());
    }

    #[test]
    fn a_failed_private_write_leaves_no_temporary_file_and_the_old_entry_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        // A name that fits, whose temporary name is longer than a file name may be: the open of the temporary file fails.
        let path = dir.path().join("n".repeat(240));
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(write_atomic_private(&path, b"new").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(mode(&path), 0o640);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        // A folder at the path: the temporary file is written, the rename fails and removes it.
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside"), "x").unwrap();
        assert!(write_atomic_private(&folder, b"new").is_err());
        assert_eq!(fs::read_to_string(folder.join("inside")).unwrap(), "x");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_private_write_never_makes_a_missing_folder_and_needs_a_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = write_atomic_private(&missing.join("secret"), b"x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(fs::symlink_metadata(&missing).is_err());
        let error = write_atomic_private(&dir.path().join(".."), b"x").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn two_locks_of_one_file_never_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let first = EditLock::acquire(&path).unwrap();
        let acquired = Arc::new(AtomicBool::new(false));
        let thread = {
            let (path, acquired) = (path.clone(), Arc::clone(&acquired));
            std::thread::spawn(move || {
                let _second = EditLock::acquire(&path).unwrap();
                acquired.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!acquired.load(Ordering::SeqCst));
        drop(first);
        thread.join().unwrap();
        assert!(acquired.load(Ordering::SeqCst));
    }
}
