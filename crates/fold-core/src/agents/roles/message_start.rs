use super::Role;
use crate::TaskStatus;

/// A task bound to a stopped worker, as [`message_start`] reads it: its calculated status and the two facts the status does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundTask {
    pub status: TaskStatus,
    /// The task has an open proposal.
    pub open_proposal: bool,
    pub archived: bool,
}

impl BoundTask {
    /// The task needs no more code from its worker now: it is archived, Done, or in Review with an open proposal. Every other state, such as In progress, Todo, or a reported `no_proposal` task in Review without a proposal, counts as coding.
    fn settled(self) -> bool {
        self.archived
            || self.status == TaskStatus::Done
            || (self.status == TaskStatus::Review && self.open_proposal)
    }
}

/// The plain facts of a stopped or failed worker that owes an answer to a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageStartFacts<'a> {
    pub role: Role,
    /// The tasks bound to the worker.
    pub tasks: &'a [BoundTask],
    /// fold owes the worker a resume for its own work, for a task worker requested changes, failed integration checks, a send-back or failed proposal checks, and for a reviewer a new version to review or the conflict of an open proposal that it approved and whose review claim it holds.
    pub owed_resume: bool,
    /// The worker limits refuse a start of the worker now: [`super::check_limits`] answers `worker_limit_reached`, or, without `owed_resume`, the owed-first check of the start ([`super::check_owed_first`]) does. With `owed_resume` only [`super::check_limits`] counts, because the owed resume takes its own turn among the owed resumes, and the messages wait for it while the limits have room.
    pub limits_refuse: bool,
}

/// What fold does with a stopped worker that owes an answer to a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageStart {
    /// Start the worker in its own session for one answer turn. With `beyond_limits` the start skips the worker limits, because the worker only answers and stops again.
    Start { beyond_limits: bool },
    /// Start nothing for the message: the owed resume of the worker's own work starts it and tells the work first, and the worker answers once it stops again.
    Wait,
    /// Send the messages on to the worker's lead.
    Forward,
}

/// Decides how a stopped worker answers the messages it owes. Owed work comes first: while its resume can take a place the message waits for it, and when the limits refuse that resume too the messages go to the lead. Without owed work the worker starts when the limits let it, and the messages go to the lead when they refuse. The one exception is a task worker that is not coding, with every bound task settled (see [`BoundTask`]): it starts beyond the limits, because an answer turn writes no code and the worker stops again once it has answered, so a person's question reaches the author of a proposal and not the lead. A task worker without bound tasks counts as not coding. A reviewer keeps the limits, because its bound work is a review and not a task. The gates outside the limits stay with the caller and come first: a lost session, a park, the supervised main and a paused project.
pub fn message_start(facts: &MessageStartFacts<'_>) -> MessageStart {
    if facts.owed_resume {
        return if facts.limits_refuse {
            MessageStart::Forward
        } else {
            MessageStart::Wait
        };
    }
    if !facts.limits_refuse {
        return MessageStart::Start {
            beyond_limits: false,
        };
    }
    if facts.role == Role::TaskWorker && facts.tasks.iter().all(|task| task.settled()) {
        return MessageStart::Start {
            beyond_limits: true,
        };
    }
    MessageStart::Forward
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AreaName;
    use crate::agents::roles::{WorkerLimits, check_limits};

    const LIMITS: WorkerLimits = WorkerLimits {
        task_worker: 2,
        reviewer: 1,
        max_per_area: None,
    };

    const STATUSES: [TaskStatus; 5] = [
        TaskStatus::Backlog,
        TaskStatus::Todo,
        TaskStatus::InProgress,
        TaskStatus::Review,
        TaskStatus::Done,
    ];

    fn task(status: TaskStatus, open_proposal: bool) -> BoundTask {
        BoundTask {
            status,
            open_proposal,
            archived: false,
        }
    }

    fn author_in_review() -> BoundTask {
        task(TaskStatus::Review, true)
    }

    fn coding() -> BoundTask {
        task(TaskStatus::InProgress, false)
    }

    /// Two task workers of two run, so the role is full.
    fn refused_full_role() -> bool {
        check_limits(LIMITS, Role::TaskWorker, 2, None).is_err()
    }

    fn refused_with_room() -> bool {
        check_limits(LIMITS, Role::TaskWorker, 1, None).is_err()
    }

    fn decide(
        role: Role,
        tasks: &[BoundTask],
        owed_resume: bool,
        limits_refuse: bool,
    ) -> MessageStart {
        message_start(&MessageStartFacts {
            role,
            tasks,
            owed_resume,
            limits_refuse,
        })
    }

    const BEYOND: MessageStart = MessageStart::Start {
        beyond_limits: true,
    };
    const WITHIN: MessageStart = MessageStart::Start {
        beyond_limits: false,
    };

    #[test]
    fn an_author_in_review_starts_beyond_full_limits() {
        assert!(refused_full_role());
        assert_eq!(
            decide(
                Role::TaskWorker,
                &[author_in_review()],
                false,
                refused_full_role()
            ),
            BEYOND
        );
    }

    #[test]
    fn a_full_area_lets_an_author_in_review_start_beyond_it() {
        let web = AreaName::parse("web").unwrap();
        let per_area = WorkerLimits {
            max_per_area: Some(1),
            ..LIMITS
        };
        let area_full = check_limits(per_area, Role::TaskWorker, 1, Some((&web, 1))).is_err();
        assert!(area_full, "the role has a free place, the area has none");
        assert_eq!(
            decide(Role::TaskWorker, &[author_in_review()], false, area_full),
            BEYOND
        );
        assert_eq!(
            decide(Role::TaskWorker, &[coding()], false, area_full),
            MessageStart::Forward
        );
    }

    #[test]
    fn a_coding_worker_goes_to_the_lead_when_the_limits_are_full() {
        assert_eq!(
            decide(Role::TaskWorker, &[coding()], false, refused_full_role()),
            MessageStart::Forward
        );
        assert_eq!(
            decide(
                Role::TaskWorker,
                &[task(TaskStatus::InProgress, true)],
                false,
                refused_full_role()
            ),
            MessageStart::Forward,
            "an open proposal whose changes are requested puts the task back In progress"
        );
    }

    #[test]
    fn owed_work_waits_while_the_limits_have_room_and_goes_to_the_lead_when_they_are_full() {
        assert_eq!(
            decide(
                Role::TaskWorker,
                &[author_in_review()],
                true,
                refused_with_room()
            ),
            MessageStart::Wait
        );
        assert_eq!(
            decide(
                Role::TaskWorker,
                &[author_in_review()],
                true,
                refused_full_role()
            ),
            MessageStart::Forward,
            "owed work never starts beyond the limits"
        );
        assert_eq!(decide(Role::Reviewer, &[], true, false), MessageStart::Wait);
    }

    #[test]
    fn free_limits_start_every_worker_within_them() {
        assert!(!refused_with_room());
        for role in [Role::TaskWorker, Role::Reviewer] {
            for tasks in [&[][..], &[coding()], &[author_in_review()]] {
                assert_eq!(decide(role, tasks, false, refused_with_room()), WITHIN);
            }
        }
        let leads_refused = [Role::AreaLead, Role::ReviewLead]
            .iter()
            .any(|lead| check_limits(LIMITS, *lead, 100, None).is_err());
        assert!(!leads_refused);
        assert_eq!(decide(Role::AreaLead, &[], false, leads_refused), WITHIN);
    }

    #[test]
    fn done_and_archived_tasks_are_settled_and_archived_wins_over_any_status() {
        let done = task(TaskStatus::Done, false);
        let archived = BoundTask {
            archived: true,
            ..coding()
        };
        for tasks in [
            &[done][..],
            &[archived],
            &[done, archived, author_in_review()],
        ] {
            assert_eq!(
                decide(Role::TaskWorker, tasks, false, refused_full_role()),
                BEYOND
            );
        }
    }

    #[test]
    fn one_coding_task_among_settled_ones_keeps_the_limits() {
        let mix = [
            author_in_review(),
            task(TaskStatus::Done, false),
            task(TaskStatus::Todo, false),
        ];
        assert_eq!(
            decide(Role::TaskWorker, &mix, false, refused_full_role()),
            MessageStart::Forward
        );
        assert_eq!(
            decide(
                Role::TaskWorker,
                &[author_in_review(), task(TaskStatus::Review, false)],
                false,
                refused_full_role()
            ),
            MessageStart::Forward,
            "a reported task without a proposal is in Review but is not settled"
        );
    }

    #[test]
    fn a_task_worker_without_bound_tasks_is_not_coding() {
        assert_eq!(
            decide(Role::TaskWorker, &[], false, refused_full_role()),
            BEYOND
        );
    }

    #[test]
    fn a_reviewer_keeps_the_limits() {
        let reviewers_full = check_limits(LIMITS, Role::Reviewer, 1, None).is_err();
        assert!(reviewers_full);
        assert_eq!(
            decide(
                Role::Reviewer,
                &[task(TaskStatus::Done, false)],
                false,
                reviewers_full
            ),
            MessageStart::Forward
        );
    }

    /// Every combination differs from the rule without the exception only where a task worker whose single task is settled meets full limits without owed work.
    #[test]
    fn only_a_settled_task_worker_at_full_limits_changes_the_rule() {
        let earlier = |owed_resume: bool, limits_refuse: bool| match (owed_resume, limits_refuse) {
            (true, false) => MessageStart::Wait,
            (false, false) => WITHIN,
            (_, true) => MessageStart::Forward,
        };
        for role in [Role::TaskWorker, Role::Reviewer] {
            for status in STATUSES {
                for open_proposal in [false, true] {
                    for archived in [false, true] {
                        for owed_resume in [false, true] {
                            for limits_refuse in [false, true] {
                                let bound = BoundTask {
                                    status,
                                    open_proposal,
                                    archived,
                                };
                                let settled = archived
                                    || status == TaskStatus::Done
                                    || (status == TaskStatus::Review && open_proposal);
                                let expected = if role == Role::TaskWorker
                                    && settled
                                    && !owed_resume
                                    && limits_refuse
                                {
                                    BEYOND
                                } else {
                                    earlier(owed_resume, limits_refuse)
                                };
                                assert_eq!(
                                    decide(role, &[bound], owed_resume, limits_refuse),
                                    expected,
                                    "{role} {bound:?} owed {owed_resume} refused {limits_refuse}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
