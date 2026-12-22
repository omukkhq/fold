use std::io;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// The file in the worker's folder that holds the end of omp's stderr, for a person who reads why a process failed. fold's own log lines never carry it.
pub(super) const FILE: &str = "omp-stderr.log";

/// The file that the previous `FILE` becomes when it is full or when the next omp process starts.
pub(super) const OLDER: &str = "omp-stderr.1.log";

/// The most bytes of omp's stderr in one file, so the two files never hold more than twice this.
const LIMIT: u64 = 64 * 1024;

/// Copies `stderr` into [`FILE`] in `dir` in a task of its own until omp closes it. The file of the previous process becomes [`OLDER`]. A file that cannot be written stops the copy, never the worker, and the pipe is drained to its end, so omp never blocks on a full pipe.
pub(super) fn keep(
    stderr: impl AsyncRead + Unpin + Send + 'static,
    dir: PathBuf,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(copy(stderr, dir, LIMIT))
}

async fn copy(mut stderr: impl AsyncRead + Unpin, dir: PathBuf, limit: u64) {
    let mut file = start(&dir).await.ok();
    let mut written = 0_u64;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let Some(open) = file.as_mut() else {
            continue;
        };
        let bytes = buffer.get(..read).unwrap_or_default();
        let size = u64::try_from(read).unwrap_or(u64::MAX);
        if written.saturating_add(size) > limit {
            file = start(&dir).await.ok();
            written = 0;
            let Some(open) = file.as_mut() else {
                continue;
            };
            if write(open, bytes).await.is_err() {
                file = None;
            }
        } else if write(open, bytes).await.is_err() {
            file = None;
        }
        written = written.saturating_add(size);
    }
}

/// Writes `bytes` and waits until they are in the file: a tokio file writes in the background, and omp's last lines matter most when the process ends right after them.
async fn write(file: &mut tokio::fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes).await?;
    file.flush().await
}

/// Moves [`FILE`] to [`OLDER`] and opens a new, empty [`FILE`], private to the user. A link planted at either name is replaced or refused, never followed.
async fn start(dir: &Path) -> io::Result<tokio::fs::File> {
    let (current, older) = (dir.join(FILE), dir.join(OLDER));
    let file = tokio::task::spawn_blocking(move || {
        match std::fs::rename(&current, &older) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rustix::fs::open(&current, flags, Mode::from_raw_mode(0o600))?;
        Ok(std::fs::File::from(fd))
    })
    .await
    .map_err(io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(input: &[u8], dir: &Path, limit: u64) {
        copy(input, dir.to_path_buf(), limit).await;
    }

    #[tokio::test]
    async fn keeps_the_end_of_stderr_in_two_bounded_files_and_the_previous_process_in_the_older() {
        let dir = tempfile::TempDir::new().unwrap();
        run(b"first process\n", dir.path(), 64).await;
        assert_eq!(
            std::fs::read(dir.path().join(FILE)).unwrap(),
            b"first process\n"
        );
        run(b"second process\n", dir.path(), 64).await;
        assert_eq!(
            std::fs::read(dir.path().join(OLDER)).unwrap(),
            b"first process\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join(FILE)).unwrap(),
            b"second process\n"
        );
        let long = vec![b'x'; 20_000];
        copy(&long[..], dir.path().to_path_buf(), 10_000).await;
        for name in [FILE, OLDER] {
            let size = std::fs::metadata(dir.path().join(name)).unwrap().len();
            assert!(size <= 10_000, "{name}: {size}");
        }
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn never_writes_through_a_link_planted_at_the_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"kept").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(FILE)).unwrap();
        run(b"text", dir.path(), 64).await;
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        assert!(
            std::fs::symlink_metadata(dir.path().join(FILE))
                .unwrap()
                .file_type()
                .is_file()
        );
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), b"text");
    }
}
