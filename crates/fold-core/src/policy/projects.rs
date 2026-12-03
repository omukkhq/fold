use crate::actor::Actor;
use crate::error::codes;

use super::PolicyDenied;
use super::workers::Starter;

/// A notice target sends the project's activity to an address outside fold, and its secret signs that channel, so only a named human adds, changes, removes or tests one; an agent that could add a target could send fold's activity anywhere.
pub fn can_change_notifications(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human changes where fold sends its notices",
            hint: "ask a human to run `fld notify` or open the project's Settings tab in fold's web app",
        })
    }
}

/// Bringing the remote branch into main changes main outside any proposal, so only a named human runs `fld pull`.
pub fn can_pull(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human brings the remote branch into main",
            hint: "ask a human to run `fld pull`",
        })
    }
}

/// A human change in the project folder reaches main with no task and no review: the human who made it records it, so only a named human runs `fld record`. A worker that writes the project folder is refused, and so is fold itself, which never records a change no human asked for.
pub fn can_record(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human records the changes of the project folder",
            hint: "ask a human to run `fld record` in the project folder",
        })
    }
}

/// fold writes its skills into the project folder and refreshes them after each upgrade, so main never needs them; fold itself, and only fold, makes the one revision that stops tracking them in a project whose main still holds them. A human runs `fld untrack` for any other file.
pub fn can_untrack_fold_skills(actor: &Actor) -> Result<(), PolicyDenied> {
    if matches!(actor, Actor::System) {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::INVALID_REQUEST,
            message: "only fold stops tracking its own skill files",
            hint: "run `fld untrack <path>` to stop tracking a file of the project folder",
        })
    }
}

/// The stash holds the human's own unrecorded changes and writes them into the project folder, so only a named human runs `fld stash` and `fld unstash`; an agent never puts the human's work aside.
pub fn can_stash(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human stashes the changes of the project folder",
            hint: "ask a human to run `fld stash` or `fld unstash` in the project folder",
        })
    }
}

/// A dropped stash entry is the human's own work that nothing brings back, so only a named human runs `fld stash drop` and `fld stash clear`; the main agent never gets the choice either, since it never put the work aside.
pub fn can_drop_stash(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human drops entries of the stash",
            hint: "ask a human to run `fld stash drop` or `fld stash clear` in the project folder",
        })
    }
}

/// A reset discards the human's unrecorded changes in the project folder, after a safety stash, and drops the human change that waits for the main agent with the merge workspace it made, so only a named human runs `fld reset` and `fld restore`. The main agent never gets it: the human decides to give up the change, and the main agent's own way out of a merge is to abandon its workspace.
pub fn can_reset_folder(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human resets the project folder",
            hint: "ask a human to run `fld reset` or `fld restore` in the project folder",
        })
    }
}

/// Turning Git on writes `.git` into the human's project folder, records the `.gitignore` as the human's own revision and stays on for good, so only a named human runs `fld init --with-git`.
pub fn can_enable_git(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human turns Git on",
            hint: "ask a human to run `fld init --with-git` in the project folder",
        })
    }
}

/// Renaming the project's Git branch renames a branch in the human's own repository and rewrites `.fold/config.toml`, so only a named human runs `fld git branch <name>`.
pub fn can_rename_branch(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human renames the project's Git branch",
            hint: "ask a human to run `fld git branch <name>` in the project folder",
        })
    }
}

/// Taking a project off fold, and bringing it back, changes what every person on the host sees, so only a named human does it; an agent that thinks a project should go asks the human.
pub fn can_remove_project(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human removes a project from fold or adds it back",
            hint: "ask a human to do it on the projects page",
        })
    }
}

/// `.fold/exclude` holds the human's local rules of what is never recorded, imported or proposed. Only the human and the main agent, which talks with the human, add or remove a pattern, so no worker can hide files from review by excluding them.
pub fn can_change_exclude_patterns(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::MainAgent | Starter::Human => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent and a human change .fold/exclude",
            hint: "ask the main agent, which asks the user",
        }),
    }
}

/// A project reset closes the project and moves its data into a backup folder, so only a named human starts one; an agent that thinks the project should start again asks the human.
pub fn can_reset_project(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human resets the project",
            hint: "ask a human to reset the project from the project folder",
        })
    }
}

/// A change a worker made in the project folder is the human's to judge: a named human lists it or treats it as their own, and so does the main agent, which talks with the human, when the human asks. No other agent settles it, so the worker that made a change never clears its own trace. Only a human restores it ([`can_restore_agent_changes`]).
pub fn can_settle_agent_changes(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human | Starter::MainAgent => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only a human or the main agent settles a change a worker made in the project folder",
            hint: "ask the main agent, which asks the user",
        }),
    }
}

/// A restore of a worker's change takes files of the human's project folder back to main's version, so only a named human runs it, as only a human resets the folder; the stash entry it makes keeps the files.
pub fn can_restore_agent_changes(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::Human => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human restores a change a worker made in the project folder",
            hint: "ask the user to run `fld restore <paths>` with the files the worker changed",
        }),
    }
}

/// `.fold/shared` lists the ignored files and folders every workspace links to, read-only. Only the human and the main agent, which talks with the human, change it: many ignored files are secrets such as `.env`, so no worker shares a file the human did not choose.
pub fn can_share_paths(starter: &Starter) -> Result<(), PolicyDenied> {
    match starter {
        Starter::MainAgent | Starter::Human => Ok(()),
        _ => Err(PolicyDenied {
            code: codes::MAIN_AGENT_REQUIRED,
            message: "only the main agent and a human change the shared paths",
            hint: "ask the main agent, which asks the user",
        }),
    }
}

/// A failed setup preflight usually needs something outside the tree, such as a `.env` file or a running service, which only a person knows is there; so only a named human runs the preflight again or lets task workers start despite the failure.
pub fn can_act_on_setup_preflight(actor: &Actor) -> Result<(), PolicyDenied> {
    if actor.is_human() {
        Ok(())
    } else {
        Err(PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "only a human runs the setup preflight again or lets task workers start despite it",
            hint: "ask a human to fix the setup and use the item in Needs you",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::AgentActor;
    use crate::agents::{AgentName, HumanName, WorkerName};

    #[test]
    fn only_a_human_acts_on_the_setup_preflight() {
        assert!(
            can_act_on_setup_preflight(&Actor::human(HumanName::parse("ana").unwrap())).is_ok()
        );
        assert_eq!(
            can_act_on_setup_preflight(&Actor::System)
                .unwrap_err()
                .code(),
            codes::HUMAN_REQUIRED
        );
    }

    #[test]
    fn only_a_human_removes_a_project_or_adds_it_back() {
        assert!(can_remove_project(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_remove_project(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert_eq!(denied.hint(), "ask a human to do it on the projects page");
        }
    }

    #[test]
    fn only_a_human_changes_the_notice_targets() {
        assert!(can_change_notifications(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("frontend").unwrap(),
            worker: WorkerName::parse("frontend").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_change_notifications(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
        }
    }

    #[test]
    fn only_a_human_pulls() {
        assert!(can_pull(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("frontend").unwrap(),
            worker: WorkerName::parse("frontend").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_pull(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert_eq!(denied.hint(), "ask a human to run `fld pull`");
        }
    }

    #[test]
    fn only_a_human_records_the_project_folder() {
        assert!(can_record(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_record(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld record"));
        }
    }

    #[test]
    fn only_a_human_stashes_the_project_folder() {
        assert!(can_stash(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_stash(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld stash"));
        }
    }

    #[test]
    fn only_a_human_drops_stash_entries() {
        assert!(can_drop_stash(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_drop_stash(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld stash drop"));
        }
    }

    #[test]
    fn only_a_human_resets_the_project_folder() {
        assert!(can_reset_folder(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: vec![crate::agents::Tag::parse("main").unwrap()],
        });
        for actor in [agent, Actor::System] {
            let denied = can_reset_folder(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld reset"));
        }
    }

    #[test]
    fn only_a_human_renames_the_git_branch() {
        assert!(can_rename_branch(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_rename_branch(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld git branch <name>"));
        }
    }

    #[test]
    fn only_a_human_turns_git_on() {
        assert!(can_enable_git(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::System] {
            let denied = can_enable_git(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("fld init --with-git"));
        }
    }

    #[test]
    fn only_fold_stops_tracking_its_own_skills() {
        assert!(can_untrack_fold_skills(&Actor::System).is_ok());
        let agent = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: Vec::new(),
        });
        for actor in [agent, Actor::human(HumanName::parse("ana").unwrap())] {
            let denied = can_untrack_fold_skills(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::INVALID_REQUEST);
            assert!(denied.hint().contains("fld untrack"));
        }
    }

    #[test]
    fn only_the_main_agent_or_a_human_changes_exclude_patterns() {
        use crate::agents::AreaName;
        for starter in [Starter::MainAgent, Starter::Human] {
            assert!(can_change_exclude_patterns(&starter).is_ok(), "{starter:?}");
        }
        for starter in [
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_change_exclude_patterns(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
            assert!(denied.hint().contains("main agent"), "{starter:?}");
        }
    }

    #[test]
    fn only_a_human_resets_the_project() {
        assert!(can_reset_project(&Actor::human(HumanName::parse("ana").unwrap())).is_ok());
        let main = Actor::Agent(AgentActor {
            agent: AgentName::parse("main").unwrap(),
            worker: WorkerName::parse("main").unwrap(),
            tags: vec![crate::agents::Tag::parse("main").unwrap()],
        });
        let worker = Actor::Agent(AgentActor {
            agent: AgentName::parse("backend").unwrap(),
            worker: WorkerName::parse("backend-1").unwrap(),
            tags: Vec::new(),
        });
        for actor in [main, worker, Actor::System] {
            let denied = can_reset_project(&actor).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED);
            assert!(denied.hint().contains("ask a human"));
        }
    }

    #[test]
    fn a_human_or_the_main_agent_settles_a_change_a_worker_made() {
        use crate::agents::AreaName;
        assert!(can_settle_agent_changes(&Starter::Human).is_ok());
        assert!(can_settle_agent_changes(&Starter::MainAgent).is_ok());
        for starter in [
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_settle_agent_changes(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
        }
    }

    #[test]
    fn only_a_human_restores_a_change_a_worker_made() {
        use crate::agents::AreaName;
        assert!(can_restore_agent_changes(&Starter::Human).is_ok());
        for starter in [
            Starter::MainAgent,
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_restore_agent_changes(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
        }
    }

    #[test]
    fn only_the_main_agent_and_a_human_share_paths() {
        use crate::agents::AreaName;
        assert!(can_share_paths(&Starter::MainAgent).is_ok());
        assert!(can_share_paths(&Starter::Human).is_ok());
        for starter in [
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = can_share_paths(&starter).unwrap_err();
            assert_eq!(denied.code(), codes::MAIN_AGENT_REQUIRED, "{starter:?}");
        }
    }
}
