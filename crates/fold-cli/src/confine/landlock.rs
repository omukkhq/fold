use std::io;
use std::path::Path;

use landlock::{
    ABI, AccessFs, BitFlags, Ruleset, RulesetAttr, RulesetCreated, RulesetCreatedAttr,
    RulesetStatus, path_beneath_rules,
};

use super::{ConfineError, Confinement, Unconfined};

/// The flag of `landlock_create_ruleset` that asks for the ABI version instead of a ruleset.
const CREATE_RULESET_VERSION: libc::c_uint = 1;

/// The rights a confined command keeps only below its writable paths: every file change up to ABI 4, trimmed to the kernel's ABI. Device ioctls (ABI 5) and connecting to a Unix socket by its path (ABI 9) stay open, because the confinement stops file changes and the shell keeps the network. Reading and running files stays open everywhere.
fn handled() -> BitFlags<AccessFs> {
    AccessFs::from_write(ABI::V4)
}

pub(super) fn probe() -> Confinement {
    // SAFETY: with a null attribute, a size of 0 and only the version flag, `landlock_create_ruleset` reads no memory and creates nothing; it returns the ABI version or -1 with errno.
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0_usize,
            CREATE_RULESET_VERSION,
        )
    };
    match u32::try_from(version) {
        Ok(abi) if abi >= 1 => Confinement::Landlock { abi },
        _ => match io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOSYS) => Confinement::Unconfined(Unconfined::NotInKernel),
            _ => Confinement::Unconfined(Unconfined::Disabled),
        },
    }
}

/// The `pre_exec` step that confines the child to `writable`. The ruleset and a descriptor for each existing path are made here, before the fork, so the child only applies them.
pub(super) fn restriction(
    writable: &[&Path],
) -> Result<impl FnMut() -> io::Result<()> + Send + Sync + 'static, ConfineError> {
    let rules = |error: landlock::RulesetError| ConfineError::Rules(error.to_string());
    let ruleset = Ruleset::default()
        .handle_access(handled())
        .map_err(rules)?
        .create()
        .map_err(rules)?
        .add_rules(path_beneath_rules(writable, handled()))
        .map_err(rules)?;
    let mut ruleset: Option<RulesetCreated> = Some(ruleset);
    Ok(move || {
        let Some(ruleset) = ruleset.take() else {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        };
        match ruleset.restrict_self() {
            Ok(status) if status.ruleset != RulesetStatus::NotEnforced => Ok(()),
            _ => Err(io::Error::from_raw_os_error(libc::EPERM)),
        }
    })
}
