use crate::agents::AgentName;
use crate::error::codes;

use super::PolicyDenied;

/// Where the process behind a socket session runs, read from the kernel's peer pid and its parent processes when the session starts. A worker's Bash runs as the host's user, so only its process tree tells it apart from the user's own terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionPeer {
    /// No process of a worker that fold started is an ancestor: the user's terminal, the main agent, or a peer whose pid is unknown.
    #[default]
    Unsupervised,
    /// The named worker agent of this project, or one of its descendants, runs the session.
    Worker(AgentName),
    /// A worker of another project runs the session; it is no agent of this one.
    OtherProjectWorker,
    /// A check command that fold runs for no worker, such as an integration check, runs the session; it is no agent.
    Check,
}

impl SessionPeer {
    /// The worker agent of this project whose process tree runs the session.
    pub fn worker(&self) -> Option<&AgentName> {
        match self {
            Self::Worker(agent) => Some(agent),
            Self::Unsupervised | Self::OtherProjectWorker | Self::Check => None,
        }
    }
}

/// A process under a worker, or under a check that fold runs for a worker, acts only as that worker's own agent, so a worker cannot become `main` or another agent by setting `FOLD_AGENT` in its Bash or in a check command. A check that fold runs for no worker acts as no agent.
pub fn can_bind_agent(peer: &SessionPeer, agent: &AgentName) -> Result<(), PolicyDenied> {
    match peer {
        SessionPeer::Unsupervised => Ok(()),
        SessionPeer::Worker(own) if own == agent => Ok(()),
        SessionPeer::Worker(_) | SessionPeer::OtherProjectWorker => Err(PolicyDenied {
            code: codes::WORKER_PEER_REFUSED,
            message: "a process that a fold worker started can act only as that worker's own agent",
            hint: "use the fold tools of your own session; do not set FOLD_AGENT",
        }),
        SessionPeer::Check => Err(PolicyDenied {
            code: codes::WORKER_PEER_REFUSED,
            message: "a check command that fold runs for no worker cannot act as an agent",
            hint: "a check runs the project's own commands; it does not call fold",
        }),
    }
}

/// The process tree that a socket request comes from, as the kernel's peer pid and its parent processes show it. Every process runs as the host's user and can set `FOLD_HUMAN`, so only the tree tells the person's own terminal apart from an agent's Bash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanPeer {
    /// No worker, check or personal main session of fold is an ancestor: the person's own terminal, or a peer whose pid is unknown.
    Person,
    /// A worker of any project, or a check command that fold runs, is an ancestor: a check runs commands from a file that a worker can change.
    Worker,
    /// The Claude Code process of a personal main session, which `fld claude` or `fld new` started, is an ancestor: the main agent's Bash, its hooks, or a command the person typed into that session.
    MainSession,
}

/// A worker never acts as a human, so `x-fold-human` from any process under a worker is refused. The main agent relays the user's words through its fold tools and never acts as the human itself, so a process of the personal main session names a human only for a read (`decides` false), never for a route that requires a human, such as a goal or plan decision, a delegation, a token or a sign-in link.
pub fn can_name_human(peer: HumanPeer, decides: bool) -> Result<(), PolicyDenied> {
    match (peer, decides) {
        (HumanPeer::Person, _) | (HumanPeer::MainSession, false) => Ok(()),
        (HumanPeer::Worker, _) => Err(PolicyDenied {
            code: codes::WORKER_PEER_REFUSED,
            message: "a process that a fold worker or a fold check started cannot act as a human",
            hint: "use the fold tools of your own session, or ask a human",
        }),
        (HumanPeer::MainSession, true) => Err(PolicyDenied {
            code: codes::MAIN_SESSION_PEER_REFUSED,
            message: "a process of the main agent's session cannot act as a human for a decision",
            hint: "run the command in your own terminal outside the main session, or decide in the web app; as the main agent, ask the user to do that, and relay the user's words for a plan with your fold tools",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> AgentName {
        AgentName::parse(text).unwrap()
    }

    #[test]
    fn a_worker_binds_only_to_its_own_agent() {
        let worker = SessionPeer::Worker(name("web-worker"));
        assert_eq!(can_bind_agent(&worker, &name("web-worker")), Ok(()));
        let refused = can_bind_agent(&worker, &name("main")).unwrap_err();
        assert_eq!(refused.code(), codes::WORKER_PEER_REFUSED);
        assert!(can_bind_agent(&SessionPeer::OtherProjectWorker, &name("web-worker")).is_err());
        assert_eq!(
            can_bind_agent(&SessionPeer::Unsupervised, &name("main")),
            Ok(())
        );
        assert_eq!(worker.worker(), Some(&name("web-worker")));
        assert_eq!(SessionPeer::OtherProjectWorker.worker(), None);
        let check = can_bind_agent(&SessionPeer::Check, &name("main")).unwrap_err();
        assert_eq!(check.code(), codes::WORKER_PEER_REFUSED);
        assert_eq!(SessionPeer::Check.worker(), None);
        assert_eq!(SessionPeer::default(), SessionPeer::Unsupervised);
    }

    #[test]
    fn only_the_person_decides_as_a_human_and_the_main_session_only_reads() {
        for decides in [false, true] {
            assert_eq!(can_name_human(HumanPeer::Person, decides), Ok(()));
            let worker = can_name_human(HumanPeer::Worker, decides).unwrap_err();
            assert_eq!(worker.code(), codes::WORKER_PEER_REFUSED);
            assert_eq!(
                worker.hint(),
                "use the fold tools of your own session, or ask a human"
            );
        }
        assert_eq!(can_name_human(HumanPeer::MainSession, false), Ok(()));
        let main = can_name_human(HumanPeer::MainSession, true).unwrap_err();
        assert_eq!(main.code(), codes::MAIN_SESSION_PEER_REFUSED);
        assert_eq!(
            main.hint(),
            "run the command in your own terminal outside the main session, or decide in the web app; as the main agent, ask the user to do that, and relay the user's words for a plan with your fold tools"
        );
    }
}
