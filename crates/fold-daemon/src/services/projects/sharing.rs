use std::ffi::CStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use fold_core::layout::ProjectPaths;
use fold_core::policy::{self, FolderFacts, SharedHuman, SharingSettings, StoredHuman};
use fold_core::{Clock, FoldError, HumanName, codes};
use fold_store::Store;
use fold_store::projects::{find_human, insert_shared_human, link_human_uid};

use super::ProjectError;
use crate::support::blocking;

/// The largest buffer [`account_name`] gives `getpwuid_r`; an entry longer than this counts as missing.
const MAX_PASSWD_BUFFER: usize = 1 << 20;

/// What the daemon needs to share its projects with the other users of their group: the owner's choices, the daemon's own uid and where a peer's uid and account name come from.
#[derive(Debug, Clone)]
pub struct Sharing {
    pub settings: SharingSettings,
    owner_uid: u32,
    peers: PeerSource,
}

impl Default for Sharing {
    fn default() -> Self {
        Self::new(SharingSettings::default())
    }
}

impl Sharing {
    /// The daemon's own uid owns the projects; a peer is the user the kernel reports.
    pub fn new(settings: SharingSettings) -> Self {
        Self {
            settings,
            owner_uid: rustix::process::getuid().as_raw(),
            peers: PeerSource::Kernel,
        }
    }

    /// A test runs as one user, so `seam` names each peer and `owner_uid` stands for the daemon's uid.
    #[cfg(feature = "peer-seam")]
    pub fn with_seam(settings: SharingSettings, owner_uid: u32, seam: PeerSeam) -> Self {
        Self {
            settings,
            owner_uid,
            peers: PeerSource::Seam(seam),
        }
    }

    /// The uid the daemon runs as, which must own every project folder it shares and every database it opens.
    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    /// The account name of the daemon's owner. Blocking.
    pub fn owner_account(&self) -> Option<String> {
        account_name(self.owner_uid)
    }

    /// The uid and the account name of the peer, from the uid the kernel reports for the connection. `None` when the kernel reports no uid; an account name of `None` is a uid without an entry in the account database. Blocking.
    fn peer(&self, kernel_uid: Option<u32>) -> Option<(u32, Option<String>)> {
        match &self.peers {
            PeerSource::Kernel => kernel_uid.map(|uid| (uid, account_name(uid))),
            #[cfg(feature = "peer-seam")]
            PeerSource::Seam(seam) => seam.peer(),
        }
    }
}

#[derive(Debug, Clone)]
enum PeerSource {
    Kernel,
    #[cfg(feature = "peer-seam")]
    Seam(PeerSeam),
}

/// The peer a test names for the next connections to a shared socket, in place of the kernel's peer credentials.
#[cfg(feature = "peer-seam")]
#[derive(Debug, Clone, Default)]
pub struct PeerSeam(std::sync::Arc<std::sync::Mutex<Option<SeamPeer>>>);

#[cfg(feature = "peer-seam")]
#[derive(Debug, Clone)]
struct SeamPeer {
    uid: u32,
    account: Option<String>,
}

#[cfg(feature = "peer-seam")]
impl PeerSeam {
    /// Every later connection is the peer `uid`, with `account` as its account name; `None` is a uid without an account.
    pub fn set(&self, uid: u32, account: Option<&str>) {
        *crate::support::lock(&self.0) = Some(SeamPeer {
            uid,
            account: account.map(str::to_owned),
        });
    }

    fn peer(&self) -> Option<(u32, Option<String>)> {
        crate::support::lock(&self.0)
            .clone()
            .map(|peer| (peer.uid, peer.account))
    }
}

/// The account name of `uid` from the system's account database through `getpwuid_r`, so a user that NSS knows from a directory service, not only from `/etc/passwd`, has its name. `None` for a uid without an entry or with a name that is not UTF-8. Blocking.
pub fn account_name(uid: u32) -> Option<String> {
    let mut size = 1024;
    loop {
        let mut buffer = vec![0 as libc::c_char; size];
        let mut entry = MaybeUninit::<libc::passwd>::uninit();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buffer` and `found` are live locals for the whole call, and `buffer.len()` is the size of `buffer`, so getpwuid_r writes only into memory it was given.
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &raw mut found,
            )
        };
        match code {
            0 if found.is_null() => return None,
            0 => {
                // SAFETY: on success `found` points to `entry`, which getpwuid_r filled, and its `pw_name` to a NUL-terminated string inside `buffer`; both live until the end of this block.
                let name = unsafe { CStr::from_ptr((*found).pw_name) };
                return name.to_str().ok().map(str::to_owned);
            }
            libc::EINTR => {}
            libc::ERANGE if size < MAX_PASSWD_BUFFER => size *= 2,
            _ => return None,
        }
    }
}

/// The mode, group and owner of the project folder. Blocking.
pub fn folder_facts(root: &Path) -> io::Result<FolderFacts> {
    let meta = std::fs::metadata(root)?;
    Ok(FolderFacts {
        mode: meta.mode(),
        gid: meta.gid(),
        uid: meta.uid(),
    })
}

/// Refuses a project whose `.fold/fold.db` another uid owns, with `project_owned_by_other_user` and both uids in its details. A database that is not there passes; the open reports it. Blocking.
pub fn check_database_owner(paths: &ProjectPaths, owner_uid: u32) -> Result<(), FoldError> {
    let db_uid = match std::fs::metadata(paths.db()) {
        Ok(meta) => meta.uid(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(FoldError::new(
                codes::WORKSPACE_IO,
                format!(
                    "cannot read the owner of the project database: {}",
                    error.kind()
                ),
            ));
        }
    };
    policy::can_open_database(db_uid, owner_uid).map_err(|denied| {
        FoldError::from(denied).with_details([
            ("database_uid", db_uid.into()),
            ("daemon_uid", owner_uid.into()),
        ])
    })
}

/// The human behind a connection to the shared socket of the project at `root`, as [`policy::shared_human`] decides from the peer's uid, its account name and the human the registry holds under that name. A name no human has yet is inserted with the peer's uid, and a human without a uid gets the peer's uid with [`link_human_uid`], each in the write transaction that decides again, so two first connections of one name make one human or one link: writes run one at a time, so of two peers that link one name at once the second finds the first's uid when it decides again and is refused. After its own link a peer reads the stored uid and decides once more. The human header and `FOLD_HUMAN` play no part.
pub async fn shared_peer_human(
    registry: &Store,
    clock: &dyn Clock,
    sharing: &Sharing,
    root: &Path,
    kernel_uid: Option<u32>,
) -> Result<HumanName, ProjectError> {
    let (peer, root) = (sharing.clone(), root.to_owned());
    let (facts, uid, account) = blocking(move || {
        let Some((uid, account)) = peer.peer(kernel_uid) else {
            return Err(FoldError::new(
                codes::PROJECT_NOT_SHARED,
                "the kernel reports no user for this connection",
            ));
        };
        let facts = folder_facts(&root).map_err(|error| {
            FoldError::new(
                codes::WORKSPACE_IO,
                format!("cannot read the project folder: {}", error.kind()),
            )
        })?;
        Ok((facts, uid, account.unwrap_or_default()))
    })
    .await?;
    let decide = |stored: StoredHuman| {
        policy::shared_human(
            &facts,
            sharing.owner_uid,
            &sharing.settings,
            uid,
            &account,
            stored,
        )
        .map_err(FoldError::from)
    };
    let stored = match HumanName::parse(&account) {
        Ok(name) => stored_of(find_human(registry.read(), &name).await?.map(|row| row.uid)),
        Err(_) => StoredHuman::Absent,
    };
    let name = match decide(stored)? {
        SharedHuman::Known(name) => return Ok(name),
        SharedHuman::Link(name) | SharedHuman::New(name) => name,
    };
    let now = clock.now();
    registry
        .write(async |tx| -> Result<HumanName, ProjectError> {
            let stored = stored_of(find_human(tx.conn(), &name).await?.map(|row| row.uid));
            let linked = match decide(stored)? {
                SharedHuman::Known(name) => return Ok(name),
                SharedHuman::New(name) => {
                    insert_shared_human(tx, &name, uid, now).await?;
                    return Ok(name);
                }
                SharedHuman::Link(name) => {
                    link_human_uid(tx, &name, uid).await?;
                    name
                }
            };
            let stored = stored_of(find_human(tx.conn(), &linked).await?.map(|row| row.uid));
            match decide(stored)? {
                SharedHuman::Known(name) => Ok(name),
                SharedHuman::New(_) | SharedHuman::Link(_) => Err(FoldError::new(
                    codes::INTERNAL_ERROR,
                    "the uid link of a human did not hold",
                )
                .into()),
            }
        })
        .await
}

/// The human that `x-fold-human` names on the daemon's own socket, registered on first use. A human that another account owns, as a link on a shared socket made it, is refused with `linked_human_refused`, as [`policy::can_act_as_human_on_owner_socket`] decides, because any process of the owner can set the header.
pub async fn owner_socket_human(
    registry: &Store,
    clock: &dyn Clock,
    sharing: &Sharing,
    name: &HumanName,
) -> Result<HumanName, ProjectError> {
    let row = super::ensure_human(registry, clock, name).await?;
    policy::can_act_as_human_on_owner_socket(row.uid, sharing.owner_uid)
        .map_err(FoldError::from)?;
    Ok(row.name)
}

fn stored_of(row: Option<Option<u32>>) -> StoredHuman {
    match row {
        None => StoredHuman::Absent,
        Some(uid) => StoredHuman::Present { uid },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_uid_has_an_account_name_and_an_unused_uid_has_none() {
        let own = rustix::process::getuid().as_raw();
        let name = account_name(own);
        assert!(name.as_deref().is_some_and(|name| !name.is_empty()));
        assert_eq!(account_name(u32::MAX - 7), None);
    }

    #[test]
    fn a_missing_database_passes_and_one_of_another_uid_is_refused_with_both_uids() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        let own = rustix::process::getuid().as_raw();
        assert!(check_database_owner(&paths, own + 1).is_ok());
        std::fs::create_dir(paths.fold_dir()).unwrap();
        std::fs::write(paths.db(), b"").unwrap();
        assert!(check_database_owner(&paths, own).is_ok());
        let refused = check_database_owner(&paths, own + 1).unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_OWNED_BY_OTHER_USER);
        let details = refused.details().unwrap();
        assert_eq!(details["database_uid"], own);
        assert_eq!(details["daemon_uid"], own + 1);
    }

    #[test]
    fn the_folder_facts_are_the_folders_own() {
        let dir = tempfile::tempdir().unwrap();
        let facts = folder_facts(dir.path()).unwrap();
        assert_eq!(facts.uid, rustix::process::getuid().as_raw());
        assert_eq!(facts.mode & 0o700, 0o700);
    }
}
