#![cfg(test)]

use std::os::unix::fs::{PermissionsExt, symlink};

use crate::common::{DaemonGuard, Host, daemons};

/// A link main tracks into a folder its owner cannot read stays through a clean, and `fld checks clean` names it with its target.
#[tokio::test(flavor = "multi_thread")]
async fn fld_checks_clean_names_the_link_it_cannot_read_and_its_target() {
    let host = Host::new().await;
    let root = host.dir.path().join("site");
    std::fs::create_dir_all(&root).unwrap();
    let locked = host.dir.path().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    let target = locked.join("python");
    std::fs::write(&target, "").unwrap();
    symlink(&target, root.join("py")).unwrap();
    let init = host
        .fold(&["init"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // A clean leaves a missing check directory missing, so make it; the clean then fills it with main's tracked files.
    std::fs::create_dir_all(root.join(".fold/checks/main")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A root user reads the folder anyway, and the clean has nothing to name then.
    let denied = std::fs::read_dir(&locked).is_err();
    let output = host
        .fold(&["checks", "clean"], &root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await;
    // The clean starts the daemon, so the guard looks for it only now.
    let guard = DaemonGuard(daemons(&host.default_socket()));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!guard.0.is_empty(), "the clean started a daemon to stop");
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    let unreadable = if denied {
        format!(
            "cannot read py -> {}\n1 unreadable path in .fold/checks/main: a setup run as the daemon's user fails there, so fix the owner or mode by hand\n",
            target.display()
        )
    } else {
        String::new()
    };
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("fold's check directory holds no ignored file to remove\n{unreadable}")
    );
    guard.stop().await;
}
