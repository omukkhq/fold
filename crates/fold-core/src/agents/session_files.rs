use crate::time::Timestamp;

/// Why fold keeps the files of a session that its agent last used before the `session_days` window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKeep {
    /// Its last turn ended for a cause outside it, and fold owes it a re-run in the session.
    Waiting,
    /// An agent stopped the worker to wait for its go, which resumes the session.
    Parked,
    /// fold owes the worker a resume of the session.
    OwedResume,
    /// A message waits for the worker, which fold resumes to answer it.
    OwedMessage,
    /// A queued start names the agent.
    Queued,
    /// It is the main agent's newest session, which `fld claude` continues.
    MainSession,
    /// A file of the session is no plain file or folder, or the folders above it are not those fold owns.
    InvalidPath,
    /// The removal failed; the next run tries again.
    Failed,
}

/// What fold does, or would do, with the files of one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDecision {
    Remove,
    Keep(SessionKeep),
}

/// What still ties a session whose agent last used it before the window to a resume. Only the current session of a worker row that has ended is ever resumed, and a running row's session is never past the window; a session the row left for another one has no ties but the main agent's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionTies {
    pub waiting: bool,
    pub parked: bool,
    pub owed_resume: bool,
    pub owed_message: bool,
    pub queued: bool,
    pub main_session: bool,
}

/// The instant before which an agent's last use of a session lets its files go: `session_days` before `now`. `None` for 0, which `config.toml` refuses, so no session ever goes.
pub fn session_cutoff(now: Timestamp, session_days: u64) -> Option<Timestamp> {
    if session_days == 0 {
        return None;
    }
    crate::removal::window_cutoff(now, session_days)
}

/// Whether the files of a session go: only once nothing can resume it, so the start that comes next for its agent begins a new session either way.
pub fn decide_session(ties: SessionTies) -> SessionDecision {
    let keep = if ties.main_session {
        SessionKeep::MainSession
    } else if ties.waiting {
        SessionKeep::Waiting
    } else if ties.parked {
        SessionKeep::Parked
    } else if ties.owed_resume {
        SessionKeep::OwedResume
    } else if ties.owed_message {
        SessionKeep::OwedMessage
    } else if ties.queued {
        SessionKeep::Queued
    } else {
        return SessionDecision::Remove;
    };
    SessionDecision::Keep(keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_goes_only_once_nothing_can_resume_it() {
        assert_eq!(
            decide_session(SessionTies::default()),
            SessionDecision::Remove
        );
        let cases = [
            (
                SessionTies {
                    main_session: true,
                    waiting: true,
                    ..SessionTies::default()
                },
                SessionKeep::MainSession,
            ),
            (
                SessionTies {
                    waiting: true,
                    parked: true,
                    ..SessionTies::default()
                },
                SessionKeep::Waiting,
            ),
            (
                SessionTies {
                    parked: true,
                    owed_resume: true,
                    ..SessionTies::default()
                },
                SessionKeep::Parked,
            ),
            (
                SessionTies {
                    owed_resume: true,
                    owed_message: true,
                    ..SessionTies::default()
                },
                SessionKeep::OwedResume,
            ),
            (
                SessionTies {
                    owed_message: true,
                    queued: true,
                    ..SessionTies::default()
                },
                SessionKeep::OwedMessage,
            ),
            (
                SessionTies {
                    queued: true,
                    ..SessionTies::default()
                },
                SessionKeep::Queued,
            ),
        ];
        for (ties, keep) in cases {
            assert_eq!(
                decide_session(ties),
                SessionDecision::Keep(keep),
                "{ties:?}"
            );
        }
    }

    #[test]
    fn the_cutoff_lies_session_days_back_and_0_keeps_every_session() {
        let now = Timestamp::from_millis(10 * 24 * 60 * 60 * 1000).unwrap();
        assert_eq!(
            session_cutoff(now, 3),
            Some(Timestamp::from_millis(7 * 24 * 60 * 60 * 1000).unwrap())
        );
        assert_eq!(session_cutoff(now, 0), None);
        assert_eq!(session_cutoff(now, u64::MAX), None);
    }
}
