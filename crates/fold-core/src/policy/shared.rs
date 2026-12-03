use crate::agents::HumanName;
use crate::error::codes;

use super::PolicyDenied;

/// The group-write bit of a folder's mode.
const GROUP_WRITE: u32 = 0o020;

/// What the project folder's inode says, read by the caller: the permission bits, the owning group and the owning user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderFacts {
    pub mode: u32,
    pub gid: u32,
    pub uid: u32,
}

/// The sharing choices of the daemon's owner. A project is shared by default; the owner can turn sharing off, limit it to one group, or limit it to named humans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharingSettings {
    pub enabled: bool,
    /// The group id that sharing is limited to; `None` takes the folder's own group.
    pub group: Option<u32>,
    /// The humans who may connect; `None` allows every member of the folder's group.
    pub humans: Option<Vec<HumanName>>,
}

impl Default for SharingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            group: None,
            humans: None,
        }
    }
}

/// A project is shared with the other users of its group when its folder is group-writable and belongs to the daemon's owner: the folder's mode is the owner's own decision, and a folder of another user never makes the daemon serve it. The settings can still turn sharing off, or limit it to a group that is the folder's group.
pub fn is_shared(folder: &FolderFacts, owner_uid: u32, settings: &SharingSettings) -> bool {
    settings.enabled
        && folder.uid == owner_uid
        && folder.mode & GROUP_WRITE != 0
        && settings.group.is_none_or(|group| group == folder.gid)
}

/// A daemon opens or registers only a project whose `.fold/fold.db` its own uid owns, so a second user's daemon never writes the database of a project that another user shares with it. `db_uid` is the owner of the file, read by the caller.
pub fn can_open_database(db_uid: u32, daemon_uid: u32) -> Result<(), PolicyDenied> {
    if db_uid == daemon_uid {
        return Ok(());
    }
    Err(PolicyDenied {
        code: codes::PROJECT_OWNED_BY_OTHER_USER,
        message: "the database of this project belongs to another user",
        hint: "run fld as the user who owns the project; its daemon serves the project to its group",
    })
}

/// What the host registry holds under the peer's account name, read by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredHuman {
    Absent,
    /// `uid` is the uid of the account that owns the human: the peer that made it on a shared socket, or the peer that a link recorded on it. `None` for a human made another way, such as by the owner's socket, a stored fold name or a web token, that no shared-socket peer has linked yet.
    Present {
        uid: Option<u32>,
    },
}

/// The human that [`shared_human`] admits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedHuman {
    /// No human has the name yet: the caller creates it with the peer's uid.
    New(HumanName),
    /// The stored human has the peer's uid: the peer made it on a shared socket, or a link recorded the uid.
    Known(HumanName),
    /// A human made another way, such as by a web token, has no uid yet: the caller records the peer's uid on it and admits the peer. The account name is the one the kernel and the account database give, so the link goes to the same-named account only.
    Link(HumanName),
}

impl SharedHuman {
    pub fn name(&self) -> &HumanName {
        match self {
            Self::New(name) | Self::Known(name) | Self::Link(name) => name,
        }
    }
}

/// The human behind a connection to a shared project's socket, from the peer's uid and its account name that the kernel and the account database give, never from a name that the client sends. An account name that is no valid human name, a project that is not shared, and a human outside the `humans` list are all refused with `project_not_shared`, so a refused user learns nothing of the project; these gates run before the stored human counts, so a link never admits a peer they refuse. A human with no uid links to the peer; a human that another uid made or linked is refused with the same code, so no peer acts as another account's human.
pub fn shared_human(
    folder: &FolderFacts,
    owner_uid: u32,
    settings: &SharingSettings,
    peer_uid: u32,
    account: &str,
    stored: StoredHuman,
) -> Result<SharedHuman, PolicyDenied> {
    let refused = || PolicyDenied {
        code: codes::PROJECT_NOT_SHARED,
        message: "this project is not shared with this account",
        hint: "ask the owner of the project to share it with your group and your account",
    };
    if !is_shared(folder, owner_uid, settings) {
        return Err(refused());
    }
    let human = HumanName::parse(account).map_err(|_| refused())?;
    if let Some(allowed) = &settings.humans
        && !allowed.contains(&human)
    {
        return Err(refused());
    }
    match stored {
        StoredHuman::Absent => Ok(SharedHuman::New(human)),
        StoredHuman::Present { uid: None } => Ok(SharedHuman::Link(human)),
        StoredHuman::Present { uid: Some(uid) } => {
            if uid == peer_uid {
                Ok(SharedHuman::Known(human))
            } else {
                Err(PolicyDenied {
                    code: codes::PROJECT_NOT_SHARED,
                    message: "the name of this account belongs to a human of another account",
                    hint: "connect under the account that owns this human",
                })
            }
        }
    }
}

/// How a web token is used for a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenUse {
    /// A sign-in to the web application with a token.
    SignIn,
    /// Making a token for the human, as `fld token create` does.
    Create,
}

/// A human that has a uid belongs to that account: a web token for it, made by the owner or by anyone who learns its name, would let a second person act as that account's human. So a token neither signs it in nor is made for it. The account's own sign-in link from the shared socket, which [`can_run_shared_command`] decides, stays its way into the web application. `stored_uid` is the uid of the stored human, `None` for a human that no account owns.
pub fn can_use_web_token(stored_uid: Option<u32>, usage: TokenUse) -> Result<(), PolicyDenied> {
    if stored_uid.is_none() {
        return Ok(());
    }
    let message = match usage {
        TokenUse::SignIn => "a web token cannot sign in a human that an account owns",
        TokenUse::Create => "a web token cannot be made for a human that an account owns",
    };
    Err(PolicyDenied {
        code: codes::LINKED_HUMAN_REFUSED,
        message,
        hint: "the person of that account runs fld web in the project folder to get a sign-in link",
    })
}

/// The owner's socket names its human with `FOLD_HUMAN` or `x-fold-human`, which any process of the owner can set. A human that another account owns is that account's alone, so the owner's socket acts as it only when the uid is the owner's own. `stored_uid` is the uid of the stored human, `None` for a human that no account owns.
pub fn can_act_as_human_on_owner_socket(
    stored_uid: Option<u32>,
    owner_uid: u32,
) -> Result<(), PolicyDenied> {
    match stored_uid {
        None => Ok(()),
        Some(uid) if uid == owner_uid => Ok(()),
        Some(_) => Err(PolicyDenied {
            code: codes::LINKED_HUMAN_REFUSED,
            message: "this human belongs to another account; the owner's socket cannot act as it",
            hint: "set FOLD_HUMAN to your own name; that account itself runs fld web for its own sign-in link",
        }),
    }
}

/// Every command that a client of a project socket can send, as the daemon classifies the request. A request that matches no variant is [`SocketCommand::Unknown`]. [`shared_class`] has no wildcard arm, so a new variant does not compile until it has a class, and a command that is not listed here is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketCommand {
    Status,
    Log,
    Checks,
    Cost,
    Transcript,
    GitStatus,
    Record,
    Stash,
    Unstash,
    Reset,
    Restore,
    Share,
    Unshare,
    Untrack,
    /// A one-time sign-in link for the web application. `for_name` is the name the client asked for; `None` asks for the caller's own.
    WebSignIn {
        for_name: Option<String>,
    },
    Serve,
    Restart,
    Setup,
    Token,
    Account,
    Gc,
    Pause,
    Resume,
    Init,
    Remote,
    Push,
    Pull,
    /// A request for a project other than the one whose socket carries it.
    OtherProject,
    /// The MCP or agent handshake: a shared socket serves humans only.
    Mcp,
    Unknown,
}

/// What a human on a shared socket may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedClass {
    /// Reads of the project: status, log, checks, cost, transcript, git status.
    Read,
    /// Changes of the project folder that the human makes as themselves.
    FolderChange,
    /// A sign-in link for the calling human only.
    WebSignIn,
}

fn shared_class(command: &SocketCommand) -> Option<SharedClass> {
    match command {
        SocketCommand::Status
        | SocketCommand::Log
        | SocketCommand::Checks
        | SocketCommand::Cost
        | SocketCommand::Transcript
        | SocketCommand::GitStatus => Some(SharedClass::Read),
        SocketCommand::Record
        | SocketCommand::Stash
        | SocketCommand::Unstash
        | SocketCommand::Reset
        | SocketCommand::Restore
        | SocketCommand::Share
        | SocketCommand::Unshare
        | SocketCommand::Untrack => Some(SharedClass::FolderChange),
        SocketCommand::WebSignIn { .. } => Some(SharedClass::WebSignIn),
        SocketCommand::Serve
        | SocketCommand::Restart
        | SocketCommand::Setup
        | SocketCommand::Token
        | SocketCommand::Account
        | SocketCommand::Gc
        | SocketCommand::Pause
        | SocketCommand::Resume
        | SocketCommand::Init
        | SocketCommand::Remote
        | SocketCommand::Push
        | SocketCommand::Pull
        | SocketCommand::OtherProject
        | SocketCommand::Mcp
        | SocketCommand::Unknown => None,
    }
}

/// A human on a shared socket runs the listed reads and folder changes, and asks for a sign-in link for their own name. Everything else is refused: the host's commands, other projects, the agent handshake, and a sign-in link for any other name. `human` is the name that [`shared_human`] admitted. It returns the class that admitted the command.
pub fn can_run_shared_command(
    human: &HumanName,
    command: &SocketCommand,
) -> Result<SharedClass, PolicyDenied> {
    let Some(class) = shared_class(command) else {
        return Err(PolicyDenied {
            code: codes::SHARED_COMMAND_REFUSED,
            message: "a human on a shared project socket cannot run this command",
            hint: "ask the owner of the project to run it on the host",
        });
    };
    if let SocketCommand::WebSignIn {
        for_name: Some(name),
    } = command
        && name != human.as_str()
    {
        return Err(PolicyDenied {
            code: codes::SHARED_COMMAND_REFUSED,
            message: "a sign-in link is only for the human who asks for it",
            hint: "ask for a sign-in link under your own account",
        });
    }
    Ok(class)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: u32 = 1000;
    const GROUP: u32 = 2000;
    const PEER: u32 = 1001;

    fn folder(mode: u32) -> FolderFacts {
        FolderFacts {
            mode,
            gid: GROUP,
            uid: OWNER,
        }
    }

    fn human(name: &str) -> HumanName {
        HumanName::parse(name).unwrap()
    }

    #[test]
    fn a_group_writable_folder_is_shared() {
        let settings = SharingSettings::default();
        assert!(is_shared(&folder(0o775), OWNER, &settings));
        assert!(is_shared(&folder(0o2770), OWNER, &settings));
    }

    #[test]
    fn a_folder_without_group_write_is_not_shared() {
        let settings = SharingSettings::default();
        assert!(!is_shared(&folder(0o755), OWNER, &settings));
        assert!(!is_shared(&folder(0o750), OWNER, &settings));
        assert!(!is_shared(&folder(0o700), OWNER, &settings));
    }

    #[test]
    fn a_folder_of_another_user_is_not_shared() {
        assert!(!is_shared(
            &folder(0o775),
            OWNER + 1,
            &SharingSettings::default()
        ));
    }

    #[test]
    fn the_owner_turns_sharing_off() {
        let settings = SharingSettings {
            enabled: false,
            ..SharingSettings::default()
        };
        assert!(!is_shared(&folder(0o775), OWNER, &settings));
        let refused = shared_human(
            &folder(0o775),
            OWNER,
            &settings,
            PEER,
            "ana",
            StoredHuman::Absent,
        )
        .unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED);
    }

    #[test]
    fn a_group_setting_must_match_the_folders_group() {
        let same = SharingSettings {
            group: Some(GROUP),
            ..SharingSettings::default()
        };
        assert!(is_shared(&folder(0o775), OWNER, &same));
        let other = SharingSettings {
            group: Some(GROUP + 1),
            ..SharingSettings::default()
        };
        assert!(!is_shared(&folder(0o775), OWNER, &other));
    }

    #[test]
    fn a_humans_list_refuses_a_name_not_in_it() {
        let settings = SharingSettings {
            humans: Some(vec![human("ana")]),
            ..SharingSettings::default()
        };
        assert_eq!(
            shared_human(
                &folder(0o775),
                OWNER,
                &settings,
                PEER,
                "ana",
                StoredHuman::Absent
            ),
            Ok(SharedHuman::New(human("ana")))
        );
        let refused = shared_human(
            &folder(0o775),
            OWNER,
            &settings,
            PEER,
            "bo",
            StoredHuman::Absent,
        )
        .unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED);
        let empty = SharingSettings {
            humans: Some(Vec::new()),
            ..SharingSettings::default()
        };
        assert!(
            shared_human(
                &folder(0o775),
                OWNER,
                &empty,
                PEER,
                "ana",
                StoredHuman::Absent
            )
            .is_err()
        );
    }

    #[test]
    fn without_a_humans_list_every_valid_account_name_connects() {
        let settings = SharingSettings::default();
        assert_eq!(
            shared_human(
                &folder(0o775),
                OWNER,
                &settings,
                PEER,
                "bo",
                StoredHuman::Absent
            ),
            Ok(SharedHuman::New(human("bo")))
        );
        for bad in ["", "Bo", "a.b", "a b"] {
            let refused = shared_human(
                &folder(0o775),
                OWNER,
                &settings,
                PEER,
                bad,
                StoredHuman::Absent,
            )
            .unwrap_err();
            assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED, "{bad}");
        }
        let unshared = shared_human(
            &folder(0o755),
            OWNER,
            &settings,
            PEER,
            "bo",
            StoredHuman::Absent,
        )
        .unwrap_err();
        assert_eq!(unshared.code(), codes::PROJECT_NOT_SHARED);
        assert!(!unshared.hint().is_empty());
    }

    fn decide(stored: StoredHuman) -> Result<SharedHuman, PolicyDenied> {
        shared_human(
            &folder(0o775),
            OWNER,
            &SharingSettings::default(),
            PEER,
            "ana",
            stored,
        )
    }

    #[test]
    fn only_the_owner_of_the_database_opens_it() {
        assert_eq!(can_open_database(OWNER, OWNER), Ok(()));
        let refused = can_open_database(PEER, OWNER).unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_OWNED_BY_OTHER_USER);
        assert!(!refused.hint().is_empty());
    }

    #[test]
    fn a_name_no_human_has_is_allowed_and_made_with_the_peer_uid() {
        let admitted = decide(StoredHuman::Absent).unwrap();
        assert_eq!(admitted, SharedHuman::New(human("ana")));
        assert_eq!(admitted.name(), &human("ana"));
    }

    #[test]
    fn the_peer_uid_that_made_the_human_is_allowed_again() {
        let admitted = decide(StoredHuman::Present { uid: Some(PEER) }).unwrap();
        assert_eq!(admitted, SharedHuman::Known(human("ana")));
        assert_eq!(admitted.name(), &human("ana"));
    }

    #[test]
    fn a_human_that_another_uid_made_is_refused() {
        let refused = decide(StoredHuman::Present {
            uid: Some(PEER + 1),
        })
        .unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED);
        assert!(!refused.hint().is_empty());
    }

    #[test]
    fn a_human_another_uid_made_gets_a_hint_without_a_rename() {
        let refused = decide(StoredHuman::Present {
            uid: Some(PEER + 1),
        })
        .unwrap_err();
        assert!(!refused.hint().contains("rename"), "{}", refused.hint());
        assert!(!refused.hint().contains("fld"), "{}", refused.hint());
    }

    #[test]
    fn a_human_without_a_uid_links_to_the_peer() {
        let admitted = decide(StoredHuman::Present { uid: None }).unwrap();
        assert_eq!(admitted, SharedHuman::Link(human("ana")));
        assert_eq!(admitted.name(), &human("ana"));
    }

    #[test]
    fn the_sharing_gate_runs_before_a_link() {
        let unshared = shared_human(
            &folder(0o755),
            OWNER,
            &SharingSettings::default(),
            PEER,
            "ana",
            StoredHuman::Present { uid: None },
        )
        .unwrap_err();
        assert_eq!(unshared.code(), codes::PROJECT_NOT_SHARED);
        let off = SharingSettings {
            enabled: false,
            ..SharingSettings::default()
        };
        assert!(
            shared_human(
                &folder(0o775),
                OWNER,
                &off,
                PEER,
                "ana",
                StoredHuman::Present { uid: None },
            )
            .is_err()
        );
        let others = SharingSettings {
            humans: Some(vec![human("bo")]),
            ..SharingSettings::default()
        };
        let outside = shared_human(
            &folder(0o775),
            OWNER,
            &others,
            PEER,
            "ana",
            StoredHuman::Present { uid: None },
        )
        .unwrap_err();
        assert_eq!(outside.code(), codes::PROJECT_NOT_SHARED);
        let listed = SharingSettings {
            humans: Some(vec![human("ana")]),
            ..SharingSettings::default()
        };
        assert_eq!(
            shared_human(
                &folder(0o775),
                OWNER,
                &listed,
                PEER,
                "ana",
                StoredHuman::Present { uid: None },
            ),
            Ok(SharedHuman::Link(human("ana")))
        );
    }

    #[test]
    fn a_web_token_serves_only_a_human_without_a_uid() {
        for usage in [TokenUse::SignIn, TokenUse::Create] {
            assert_eq!(can_use_web_token(None, usage), Ok(()));
            for uid in [OWNER, PEER] {
                let refused = can_use_web_token(Some(uid), usage).unwrap_err();
                assert_eq!(refused.code(), codes::LINKED_HUMAN_REFUSED, "{usage:?}");
                assert!(refused.hint().contains("fld web"), "{}", refused.hint());
            }
        }
        assert_ne!(
            can_use_web_token(Some(PEER), TokenUse::SignIn)
                .unwrap_err()
                .to_string(),
            can_use_web_token(Some(PEER), TokenUse::Create)
                .unwrap_err()
                .to_string()
        );
    }

    #[test]
    fn a_linked_human_still_gets_its_own_link_from_the_shared_socket() {
        let linked = decide(StoredHuman::Present { uid: None }).unwrap();
        assert!(can_use_web_token(Some(PEER), TokenUse::SignIn).is_err());
        for for_name in [None, Some("ana".to_owned())] {
            assert_eq!(
                can_run_shared_command(linked.name(), &SocketCommand::WebSignIn { for_name }),
                Ok(SharedClass::WebSignIn)
            );
        }
    }

    #[test]
    fn the_owner_socket_acts_only_as_a_human_without_a_uid_or_its_own() {
        assert_eq!(can_act_as_human_on_owner_socket(None, OWNER), Ok(()));
        assert_eq!(can_act_as_human_on_owner_socket(Some(OWNER), OWNER), Ok(()));
        let refused = can_act_as_human_on_owner_socket(Some(PEER), OWNER).unwrap_err();
        assert_eq!(refused.code(), codes::LINKED_HUMAN_REFUSED);
        assert!(refused.hint().contains("FOLD_HUMAN"), "{}", refused.hint());
    }

    #[test]
    fn every_hint_names_only_an_existing_command() {
        let refusals = [
            decide(StoredHuman::Present {
                uid: Some(PEER + 1),
            })
            .unwrap_err(),
            can_use_web_token(Some(PEER), TokenUse::SignIn).unwrap_err(),
            can_use_web_token(Some(PEER), TokenUse::Create).unwrap_err(),
            can_act_as_human_on_owner_socket(Some(PEER), OWNER).unwrap_err(),
        ];
        for refused in refusals {
            let hint = refused.hint();
            assert!(!hint.contains("rename"), "{hint}");
            for (at, _) in hint.match_indices("fld ") {
                let command = hint[at + 4..].split_whitespace().next().unwrap_or("");
                assert!(["web", "token"].contains(&command), "{hint}");
            }
        }
    }

    #[test]
    fn an_unshared_project_is_refused_before_the_stored_human_counts() {
        let refused = shared_human(
            &folder(0o755),
            OWNER,
            &SharingSettings::default(),
            PEER,
            "ana",
            StoredHuman::Present { uid: Some(PEER) },
        )
        .unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED);
    }

    proptest::proptest! {
        #[test]
        fn only_the_same_uid_reaches_a_stored_human(peer: u32, stored: u32) {
            let decided = shared_human(
                &folder(0o775),
                OWNER,
                &SharingSettings::default(),
                peer,
                "ana",
                StoredHuman::Present { uid: Some(stored) },
            );
            proptest::prop_assert_eq!(decided.is_ok(), peer == stored);
        }

        #[test]
        fn a_uid_decides_every_human_rule(peer: u32, stored: Option<u32>, owner: u32) {
            let decided = shared_human(
                &folder(0o775),
                OWNER,
                &SharingSettings::default(),
                peer,
                "ana",
                StoredHuman::Present { uid: stored },
            );
            let expected = match stored {
                None => Ok(SharedHuman::Link(human("ana"))),
                Some(uid) if uid == peer => Ok(SharedHuman::Known(human("ana"))),
                Some(_) => Err(codes::PROJECT_NOT_SHARED),
            };
            proptest::prop_assert_eq!(decided.map_err(|denied| denied.code()), expected);
            proptest::prop_assert_eq!(
                can_use_web_token(stored, TokenUse::SignIn).is_ok(),
                stored.is_none()
            );
            proptest::prop_assert_eq!(
                can_act_as_human_on_owner_socket(stored, owner).is_ok(),
                stored.is_none_or(|uid| uid == owner)
            );
        }
    }

    #[test]
    fn each_allowed_command_class_is_allowed() {
        let ana = human("ana");
        for command in [
            SocketCommand::Status,
            SocketCommand::Log,
            SocketCommand::Checks,
            SocketCommand::Cost,
            SocketCommand::Transcript,
            SocketCommand::GitStatus,
        ] {
            assert_eq!(
                can_run_shared_command(&ana, &command),
                Ok(SharedClass::Read),
                "{command:?}"
            );
        }
        for command in [
            SocketCommand::Record,
            SocketCommand::Stash,
            SocketCommand::Unstash,
            SocketCommand::Reset,
            SocketCommand::Restore,
            SocketCommand::Share,
            SocketCommand::Unshare,
            SocketCommand::Untrack,
        ] {
            assert_eq!(
                can_run_shared_command(&ana, &command),
                Ok(SharedClass::FolderChange),
                "{command:?}"
            );
        }
        for for_name in [None, Some("ana".to_owned())] {
            assert_eq!(
                can_run_shared_command(&ana, &SocketCommand::WebSignIn { for_name }),
                Ok(SharedClass::WebSignIn)
            );
        }
    }

    #[test]
    fn every_other_command_is_refused() {
        let ana = human("ana");
        for command in [
            SocketCommand::Serve,
            SocketCommand::Restart,
            SocketCommand::Setup,
            SocketCommand::Token,
            SocketCommand::Account,
            SocketCommand::Gc,
            SocketCommand::Pause,
            SocketCommand::Resume,
            SocketCommand::Init,
            SocketCommand::Remote,
            SocketCommand::Push,
            SocketCommand::Pull,
            SocketCommand::OtherProject,
            SocketCommand::Mcp,
            SocketCommand::Unknown,
        ] {
            let refused = can_run_shared_command(&ana, &command).unwrap_err();
            assert_eq!(refused.code(), codes::SHARED_COMMAND_REFUSED, "{command:?}");
            assert!(!refused.hint().is_empty());
        }
    }

    #[test]
    fn a_sign_in_link_for_another_name_is_refused() {
        let refused = can_run_shared_command(
            &human("ana"),
            &SocketCommand::WebSignIn {
                for_name: Some("bo".to_owned()),
            },
        )
        .unwrap_err();
        assert_eq!(refused.code(), codes::SHARED_COMMAND_REFUSED);
    }
}
