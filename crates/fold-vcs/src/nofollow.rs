use std::fs::Metadata;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

use thiserror::Error;

use crate::atomic::{temp_mode, temp_name};
use crate::paths::RepoPath;
use crate::platform::{DirHandle, file_mode};

/// What a caller notes of one file to tell a change: size, modification time and permission bits. It comes from an fstat of the open file, or from the entry itself for [`stat_file`], never from a path that could be swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The permission bits, `0o7777`.
    pub mode: u32,
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            mode: file_mode(meta),
        }
    }
}

/// Why a read, stat or write under a root was refused. Each refusal that is not `Io` names a state of the file system the caller can tell the user about.
#[derive(Debug, Error)]
pub enum NoFollowError {
    /// A symbolic link is at a folder of the path or at the file. fold never follows one.
    #[error("a symbolic link is on the path")]
    Link,
    /// A part above the file is there but is no folder.
    #[error("a part of the path above the file is not a folder")]
    NotADirectory,
    /// Something other than a regular file is at the path, such as a folder or a FIFO.
    #[error("the entry at the path is not a regular file")]
    NotRegular,
    /// Nothing is at the path.
    #[error("the file is missing")]
    MissingFile,
    /// A folder above the file is missing. No call makes a folder.
    #[error("a folder above the file is missing")]
    MissingParent,
    /// The file holds more bytes than the read's limit.
    #[error("the file is larger than the limit of the read")]
    TooLarge,
    #[error("file system error: {0}")]
    Io(#[from] io::Error),
}

/// The folder that holds `path` and the file's name. The root is opened by its path, which is the one lookup that follows a link, because fold chose it. Each folder below it is entered through the handle of the one above with `O_NOFOLLOW`, so a folder swapped for a link at any moment is refused and never sends the call out of the root.
fn parent_of<'p>(root: &Path, path: &'p RepoPath) -> Result<(DirHandle, &'p [u8]), NoFollowError> {
    let (parents, name) = path.parents_and_name();
    let mut dir = DirHandle::open(root)?;
    for part in parents {
        let next = match dir.child(part) {
            Ok(Some(next)) => next,
            Ok(None) => return Err(refusal(&dir, part, NoFollowError::NotADirectory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(NoFollowError::MissingParent);
            }
            Err(error) => return Err(error.into()),
        };
        dir = next;
    }
    Ok((dir, name))
}

/// Tells a link from the other things `name` can be once a no-follow open refused it: `other` for anything that is not a link, and the file's or folder's absence when the entry went away in between.
fn refusal(dir: &DirHandle, name: &[u8], other: NoFollowError) -> NoFollowError {
    match dir.metadata(name) {
        Ok(meta) if meta.file_type().is_symlink() => NoFollowError::Link,
        Ok(_) => other,
        Err(error) if error.kind() == io::ErrorKind::NotFound => match other {
            NoFollowError::NotADirectory => NoFollowError::MissingParent,
            _ => NoFollowError::MissingFile,
        },
        Err(error) => error.into(),
    }
}

/// Opens the regular file `name` of `dir` for reading, refusing a link, a missing file and anything that is not a regular file.
fn open_file(dir: &DirHandle, name: &[u8]) -> Result<(std::fs::File, Metadata), NoFollowError> {
    match dir.open_regular(name) {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(refusal(dir, name, NoFollowError::NotRegular)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(NoFollowError::MissingFile),
        Err(error) => Err(error.into()),
    }
}

/// The metadata of the regular file `name` of `dir`, read from the entry without opening it, so a file the caller cannot read still has one; a link, a missing file and anything that is not a regular file are refused.
fn regular_entry(dir: &DirHandle, name: &[u8]) -> Result<Metadata, NoFollowError> {
    let meta = dir.metadata(name).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            NoFollowError::MissingFile
        } else {
            error.into()
        }
    })?;
    if meta.file_type().is_symlink() {
        Err(NoFollowError::Link)
    } else if meta.is_file() {
        Ok(meta)
    } else {
        Err(NoFollowError::NotRegular)
    }
}

/// Reads the regular file at `path` below `root`, and the stamp of the same open file, so the content and the stamp describe one version. No link is followed at a folder or at the file. A file of more than `limit` bytes is refused with [`NoFollowError::TooLarge`] before anything is read, and a file that grows past `limit` during the read is refused too, so another process can never make the call hold more than `limit + 1` bytes; a size check before the call could not give that, because the file can be replaced between the two. Blocking.
pub fn read_file(
    root: &Path,
    path: &RepoPath,
    limit: u64,
) -> Result<(Vec<u8>, Stamp), NoFollowError> {
    let (dir, name) = parent_of(root, path)?;
    let (file, meta) = open_file(&dir, name)?;
    if meta.len() > limit {
        return Err(NoFollowError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(NoFollowError::TooLarge);
    }
    Ok((bytes, Stamp::of(&file.metadata()?)))
}

/// The stamp of the regular file at `path` below `root`, read from the entry through its folder's handle without opening it, so a file the caller cannot read still has one. No link is followed at a folder or at the file. Blocking.
pub fn stat_file(root: &Path, path: &RepoPath) -> Result<Stamp, NoFollowError> {
    let (dir, name) = parent_of(root, path)?;
    Ok(Stamp::of(&regular_entry(&dir, name)?))
}

/// Replaces the regular file at `path` below `root` with `bytes`, or makes it when nothing is there, and returns the stamp of the written file. The parent folders must exist: none is made. A link at a folder or at the file is refused, never followed and never replaced.
///
/// The bytes go to a temporary file made in the parent's own handle (see [`crate::atomic::write_atomic`], whose temporary name, modes and flush order this keeps), are flushed, and renamed into place with `renameat` in that handle, so a reader sees the old file or the new one and a folder swapped for a link after the walk cannot move the write out of the root. An existing file keeps its permission bits, and its new content is never readable with wider ones; a new one gets `0o644` less the umask. The stamp is an fstat of the written file through its open descriptor, so a later change at the path differs from it. A failed write removes its temporary file. Blocking.
pub fn write_file(root: &Path, path: &RepoPath, bytes: &[u8]) -> Result<Stamp, NoFollowError> {
    let (dir, name) = parent_of(root, path)?;
    let existing = match regular_entry(&dir, name) {
        Ok(meta) => Some(file_mode(&meta)),
        Err(NoFollowError::MissingFile) => None,
        Err(error) => return Err(error),
    };
    let temp = temp_name(name);
    let written = (|| {
        let mut file = dir.create_file(&temp, temp_mode(existing))?;
        file.write_all(bytes)?;
        if let Some(mode) = existing {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        dir.rename(&temp, &dir, name)?;
        file.metadata()
    })();
    let meta = match written {
        Ok(meta) => meta,
        Err(error) => {
            let _ = dir.remove_file(&temp);
            return Err(error.into());
        }
    };
    dir.sync()?;
    Ok(Stamp::of(&meta))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::platform::with_swap_before_entering;

    const LIMIT: u64 = 1024;

    fn rel(text: &str) -> RepoPath {
        RepoPath::parse(text.as_bytes()).unwrap()
    }

    /// A root with a folder `outside` beside it that nothing may touch.
    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("f"), b"outside").unwrap();
        (dir, root, outside)
    }

    fn untouched(outside: &Path) {
        assert_eq!(fs::read(outside.join("f")).unwrap(), b"outside");
        assert_eq!(fs::read_dir(outside).unwrap().count(), 1);
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_write_makes_or_replaces_a_file_and_returns_the_stamp_of_the_written_file() {
        let (_dir, root, _) = fixture();
        fs::create_dir(root.join("sub")).unwrap();
        let stamp = write_file(&root, &rel("sub/f.txt"), b"one").unwrap();
        let meta = fs::metadata(root.join("sub/f.txt")).unwrap();
        assert_eq!(
            stamp,
            Stamp {
                size: 3,
                modified: meta.modified().ok(),
                mode: mode(&root.join("sub/f.txt")),
            }
        );
        let stamp = write_file(&root, &rel("sub/f.txt"), b"longer").unwrap();
        assert_eq!(stamp.size, 6);
        assert_eq!(stat_file(&root, &rel("sub/f.txt")).unwrap(), stamp);
        assert_eq!(
            read_file(&root, &rel("sub/f.txt"), LIMIT).unwrap(),
            (b"longer".to_vec(), stamp)
        );
        assert_eq!(fs::read_dir(root.join("sub")).unwrap().count(), 1);
        write_file(&root, &rel("top"), b"x").unwrap();
        assert_eq!(fs::read(root.join("top")).unwrap(), b"x");
    }

    #[test]
    fn a_write_keeps_the_mode_of_an_existing_file() {
        let (_dir, root, _) = fixture();
        for bits in [0o640, 0o600, 0o755, 0o444] {
            fs::write(root.join("f"), b"old").unwrap();
            fs::set_permissions(root.join("f"), fs::Permissions::from_mode(bits)).unwrap();
            let stamp = write_file(&root, &rel("f"), b"new").unwrap();
            assert_eq!(fs::read(root.join("f")).unwrap(), b"new");
            assert_eq!(mode(&root.join("f")), bits);
            assert_eq!(stamp.mode, bits);
            fs::remove_file(root.join("f")).unwrap();
        }
    }

    #[test]
    fn a_write_replaces_a_file_it_cannot_read_and_a_new_file_gets_at_most_0o644() {
        let (_dir, root, _) = fixture();
        fs::write(root.join("f"), b"old").unwrap();
        fs::set_permissions(root.join("f"), fs::Permissions::from_mode(0o200)).unwrap();
        let stamp = write_file(&root, &rel("f"), b"new").unwrap();
        assert_eq!(stamp.mode, 0o200);
        assert_eq!(mode(&root.join("f")), 0o200);
        fs::set_permissions(root.join("f"), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(root.join("f")).unwrap(), b"new");

        let stamp = write_file(&root, &rel("new"), b"x").unwrap();
        assert_eq!(stamp.mode & !0o644, 0, "{:o}", stamp.mode);
    }

    #[test]
    fn a_read_refuses_a_file_over_its_limit_before_reading_it() {
        let (_dir, root, _) = fixture();
        fs::write(root.join("f"), b"four").unwrap();
        assert_eq!(read_file(&root, &rel("f"), 4).unwrap().0, b"four");
        assert!(matches!(
            read_file(&root, &rel("f"), 3),
            Err(NoFollowError::TooLarge)
        ));
        assert!(matches!(
            read_file(&root, &rel("f"), 0),
            Err(NoFollowError::TooLarge)
        ));
        let sparse = fs::File::create(root.join("sparse")).unwrap();
        sparse.set_len(1 << 34).unwrap();
        assert!(matches!(
            read_file(&root, &rel("sparse"), LIMIT),
            Err(NoFollowError::TooLarge)
        ));
        assert!(
            NoFollowError::TooLarge
                .to_string()
                .contains("larger than the limit")
        );
    }

    /// A file of `/proc` reports a size of 0 and holds more, as a file that grows after the open does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_read_refuses_a_file_that_holds_more_than_its_size_said() {
        let root = Path::new("/proc/self");
        assert_eq!(stat_file(root, &rel("status")).unwrap().size, 0);
        assert!(matches!(
            read_file(root, &rel("status"), 3),
            Err(NoFollowError::TooLarge)
        ));
        assert!(
            read_file(root, &rel("status"), 1 << 20)
                .unwrap()
                .0
                .starts_with(b"Name:")
        );
    }

    #[test]
    fn a_missing_parent_folder_is_refused_and_none_is_made() {
        let (_dir, root, _) = fixture();
        fs::create_dir(root.join("a")).unwrap();
        for call in [
            write_file(&root, &rel("a/b/f"), b"x").map(|_| ()),
            read_file(&root, &rel("a/b/f"), LIMIT).map(|_| ()),
            stat_file(&root, &rel("a/b/f")).map(|_| ()),
        ] {
            assert!(matches!(call, Err(NoFollowError::MissingParent)));
        }
        assert_eq!(fs::read_dir(root.join("a")).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_file_is_refused_by_read_and_stat() {
        let (_dir, root, _) = fixture();
        assert!(matches!(
            read_file(&root, &rel("f"), LIMIT),
            Err(NoFollowError::MissingFile)
        ));
        assert!(matches!(
            stat_file(&root, &rel("f")),
            Err(NoFollowError::MissingFile)
        ));
    }

    #[test]
    fn a_part_that_is_a_file_is_not_a_folder() {
        let (_dir, root, _) = fixture();
        fs::write(root.join("file"), b"x").unwrap();
        for call in [
            write_file(&root, &rel("file/f"), b"y").map(|_| ()),
            read_file(&root, &rel("file/f"), LIMIT).map(|_| ()),
            stat_file(&root, &rel("file/f")).map(|_| ()),
        ] {
            assert!(matches!(call, Err(NoFollowError::NotADirectory)));
        }
        assert_eq!(fs::read(root.join("file")).unwrap(), b"x");
    }

    #[test]
    fn a_folder_or_a_fifo_at_the_file_is_not_a_regular_file() {
        let (_dir, root, _) = fixture();
        fs::create_dir(root.join("folder")).unwrap();
        let fifo = root.join("fifo");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        for name in ["folder", "fifo"] {
            for call in [
                write_file(&root, &rel(name), b"y").map(|_| ()),
                read_file(&root, &rel(name), LIMIT).map(|_| ()),
                stat_file(&root, &rel(name)).map(|_| ()),
            ] {
                assert!(matches!(call, Err(NoFollowError::NotRegular)), "{name}");
            }
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2, "no temporary file");
    }

    #[test]
    fn a_link_at_the_file_is_refused_and_its_target_stays() {
        let (_dir, root, outside) = fixture();
        symlink(outside.join("f"), root.join("link")).unwrap();
        for call in [
            write_file(&root, &rel("link"), b"y").map(|_| ()),
            read_file(&root, &rel("link"), LIMIT).map(|_| ()),
            stat_file(&root, &rel("link")).map(|_| ()),
        ] {
            assert!(matches!(call, Err(NoFollowError::Link)));
        }
        untouched(&outside);
        assert!(
            fs::symlink_metadata(root.join("link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1, "no temporary file");
    }

    #[test]
    fn a_parent_that_is_a_link_to_a_folder_outside_the_root_is_refused_and_nothing_is_written_there()
     {
        let (_dir, root, outside) = fixture();
        symlink(&outside, root.join("sub")).unwrap();
        for call in [
            write_file(&root, &rel("sub/new"), b"y").map(|_| ()),
            write_file(&root, &rel("sub/f"), b"y").map(|_| ()),
            read_file(&root, &rel("sub/f"), LIMIT).map(|_| ()),
            stat_file(&root, &rel("sub/f")).map(|_| ()),
        ] {
            assert!(matches!(call, Err(NoFollowError::Link)));
        }
        untouched(&outside);
    }

    #[test]
    fn a_folder_swapped_for_a_link_during_the_walk_is_refused() {
        let (_dir, root, outside) = fixture();
        fs::create_dir_all(root.join("a/b")).unwrap();
        let (a, moved) = (root.join("a"), root.join("a-moved"));
        let target = outside.clone();
        let result = with_swap_before_entering(
            b"b",
            move || {
                fs::rename(&a, &moved).unwrap();
                symlink(&target, &a).unwrap();
            },
            || write_file(&root, &rel("a/b/f"), b"y"),
        );
        assert!(result.is_ok());
        assert_eq!(fs::read(root.join("a-moved/b/f")).unwrap(), b"y");
        untouched(&outside);

        let (b, moved) = (root.join("a-moved/b"), root.join("a-moved/b-moved"));
        let target = outside.clone();
        fs::create_dir(root.join("a-moved/c")).unwrap();
        let result = with_swap_before_entering(
            b"b",
            move || {
                fs::rename(&b, &moved).unwrap();
                symlink(&target, &b).unwrap();
            },
            || write_file(&root, &rel("a-moved/b/f"), b"z"),
        );
        assert!(matches!(result, Err(NoFollowError::Link)));
        untouched(&outside);
    }

    #[test]
    fn a_missing_root_is_an_io_error() {
        let (dir, _, _) = fixture();
        let error = write_file(&dir.path().join("absent"), &rel("f"), b"x").unwrap_err();
        assert!(matches!(error, NoFollowError::Io(ref e) if e.kind() == io::ErrorKind::NotFound));
        assert!(error.to_string().starts_with("file system error"));
    }
}
