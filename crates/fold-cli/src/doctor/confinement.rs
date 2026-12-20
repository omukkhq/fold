use fold_cli::confine::{Confinement, Unconfined};

use super::Check;

const CONFINEMENT_CHECK: &str = "confinement";
const UNCONFINED: &str =
    "so omp builders run their shell commands unconfined and can change any file of your user";

/// How far the shell of an omp builder is confined on this host. Without Landlock omp builders still run, so the line only warns.
pub(crate) fn confinement_check(confinement: Confinement) -> Check {
    match confinement {
        Confinement::Landlock { abi } => Check::ok(
            CONFINEMENT_CHECK,
            format!(
                "Landlock ABI {abi}: the shell commands of omp builders change files only in their own folders"
            ),
        ),
        Confinement::Unconfined(Unconfined::NotLinux) => Check::warn(
            CONFINEMENT_CHECK,
            format!("Landlock is Linux only, {UNCONFINED}"),
            "run omp builders on Linux 5.13 or later, or use Claude Code builders",
        ),
        Confinement::Unconfined(Unconfined::NotInKernel) => Check::warn(
            CONFINEMENT_CHECK,
            format!("this kernel has no Landlock, {UNCONFINED}"),
            "use a Linux 5.13 or later kernel built with Landlock, or use Claude Code builders",
        ),
        Confinement::Unconfined(Unconfined::Disabled) => Check::warn(
            CONFINEMENT_CHECK,
            format!("Landlock is off on this system, {UNCONFINED}"),
            "add landlock to the lsm= kernel boot parameter, or use Claude Code builders",
        ),
    }
}
