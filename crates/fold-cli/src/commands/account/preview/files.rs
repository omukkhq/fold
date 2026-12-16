use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use fold_core::profiles::Inventory;
use fold_core::{FoldError, ProjectConfig, ProjectPaths, codes, policy};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, open, openat, statat};

use super::Registration;

use crate::init::project_root_at_or_above;
use crate::serve::Dirs;
use crate::shared_project::caller_uid;

const MAX_TOML: u64 = 1024 * 1024;
const PLAN_HINT: &str = "pass --plan NAME.toml for a file you own in $XDG_CONFIG_HOME/fold (default ~/.config/fold), outside any project. Do not use links or allow other users to write the folder or file";

fn directory(path: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
    Ok(open(path, flags, Mode::empty())?.into())
}

/// The name is a single component. Check ownership and size on the file we will read, not on a path that could change before the read.
fn read_toml(dir: &File, name: &OsStr, host_plan: bool) -> io::Result<String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = File::from(openat(dir, name, flags, Mode::empty())?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if host_plan && (metadata.uid() != caller_uid() || metadata.mode() & 0o022 != 0) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut text = String::new();
    file.take(MAX_TOML + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_TOML {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(text)
}

fn plan_error(message: impl Into<String>) -> FoldError {
    FoldError::new(codes::INVALID_CONFIG, message).with_hint(PLAN_HINT)
}

pub(super) fn plan(
    dirs: &Dirs,
    path: &Path,
    rows: &[Registration],
) -> Result<Inventory, FoldError> {
    let folder = dirs
        .config_base()
        .map_err(|_| plan_error("cannot find the host configuration folder"))?
        .join("fold");
    let name = path
        .file_name()
        .filter(|name| path == Path::new(name) || path.parent() == Some(folder.as_path()))
        .filter(|_| path.extension() == Some(OsStr::new("toml")))
        .ok_or_else(|| {
            plan_error("the plan must be a TOML file in the host configuration folder")
        })?;
    let refused =
        |error: io::Error| plan_error(format!("cannot read the host plan: {}", error.kind()));
    let canonical = folder.canonicalize().map_err(refused)?;
    if rows.iter().any(|row| canonical.starts_with(&row.root))
        || project_root_at_or_above(&canonical).is_some()
    {
        return Err(plan_error("a project cannot supply the host plan"));
    }
    let dir = directory(&folder).map_err(refused)?;
    let metadata = dir.metadata().map_err(refused)?;
    if metadata.uid() != caller_uid() || metadata.mode() & 0o022 != 0 {
        return Err(plan_error(
            "the host plan folder must be under your control",
        ));
    }
    let text = read_toml(&dir, name, true).map_err(refused)?;
    Inventory::parse(&text).map_err(|error| {
        FoldError::new(codes::INVALID_CONFIG, format!("invalid host plan: {error}"))
            .with_hint("check the plan's connections, manual groups, profiles and grants. Use the fingerprints from `fld account preview` for grants, not project names")
    })
}

/// Only an absent config file means defaults. A stale registry row or a link in its place cannot be treated as a project on the default account.
pub(super) fn project(root: &str, owner: u32) -> Result<ProjectConfig, &'static str> {
    let unavailable = "cannot read the registered project; check its folder and .fold database";
    let paths = ProjectPaths::new(root);
    if paths.root().canonicalize().map_err(|_| unavailable)? != paths.root() {
        return Err(unavailable);
    }
    let dir = directory(&paths.fold_dir()).map_err(|_| unavailable)?;
    let db = statat(
        &dir,
        paths.db().file_name().ok_or(unavailable)?,
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(|_| unavailable)?;
    if FileType::from_raw_mode(db.st_mode) != FileType::RegularFile {
        return Err(unavailable);
    }
    policy::can_open_database(db.st_uid, owner)
        .map_err(|_| "another user owns the project database; run fld as its owner")?;
    let config = paths.config();
    match read_toml(&dir, config.file_name().ok_or(unavailable)?, false) {
        Ok(text) => ProjectConfig::from_toml(&text)
            .map_err(|_| "invalid .fold/config.toml; check the project settings"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ProjectConfig::default()),
        Err(_) => Err("cannot read .fold/config.toml; check the file and its permissions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_users_database_cannot_supply_a_replacement_config() {
        let root = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(root.path().canonicalize().unwrap());
        std::fs::create_dir(paths.fold_dir()).unwrap();
        std::fs::write(paths.db(), []).unwrap();
        std::fs::write(paths.config(), "account = \"work-b\"").unwrap();
        let name = paths.root().to_str().unwrap();
        assert_eq!(
            project(name, caller_uid())
                .unwrap()
                .account
                .unwrap()
                .as_str(),
            "work-b"
        );
        let refused = project(name, caller_uid().wrapping_add(1)).unwrap_err();
        assert!(refused.contains("another user owns the project database"));
    }
}
