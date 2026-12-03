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

/// The human behind a connection to a shared project's socket, from the peer's account name that the kernel and the account database give, never from a name that the client sends. An account name that is no valid human name, a project that is not shared, and a human outside the `humans` list are all refused with `project_not_shared`, so a refused user learns nothing of the project.
pub fn shared_human(
    folder: &FolderFacts,
    owner_uid: u32,
    settings: &SharingSettings,
    account: &str,
) -> Result<HumanName, PolicyDenied> {
    let refused = || PolicyDenied {
        code: codes::PROJECT_NOT_SHARED,
        message: "this project is not shared with this account",
        hint: "ask the owner of the project to share it with your group and your account",
    };
    if !is_shared(folder, owner_uid, settings) {
        return Err(refused());
    }
    let human = HumanName::parse(account).map_err(|_| refused())?;
    match &settings.humans {
        Some(allowed) if !allowed.contains(&human) => Err(refused()),
        _ => Ok(human),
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

/// A human on a shared socket runs the listed reads and folder changes, and asks for a sign-in link for their own name. Everything else is refused: the host's commands, other projects, the agent handshake, and a sign-in link for any other name. `human` is the value of [`shared_human`]. It returns the class that admitted the command.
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
        let refused = shared_human(&folder(0o775), OWNER, &settings, "ana").unwrap_err();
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
            shared_human(&folder(0o775), OWNER, &settings, "ana"),
            Ok(human("ana"))
        );
        let refused = shared_human(&folder(0o775), OWNER, &settings, "bo").unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED);
        let empty = SharingSettings {
            humans: Some(Vec::new()),
            ..SharingSettings::default()
        };
        assert!(shared_human(&folder(0o775), OWNER, &empty, "ana").is_err());
    }

    #[test]
    fn without_a_humans_list_every_valid_account_name_connects() {
        let settings = SharingSettings::default();
        assert_eq!(
            shared_human(&folder(0o775), OWNER, &settings, "bo"),
            Ok(human("bo"))
        );
        for bad in ["", "Bo", "a.b", "a b"] {
            let refused = shared_human(&folder(0o775), OWNER, &settings, bad).unwrap_err();
            assert_eq!(refused.code(), codes::PROJECT_NOT_SHARED, "{bad}");
        }
        let unshared = shared_human(&folder(0o755), OWNER, &settings, "bo").unwrap_err();
        assert_eq!(unshared.code(), codes::PROJECT_NOT_SHARED);
        assert!(!unshared.hint().is_empty());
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
