use proptest::prelude::*;

use super::*;
use crate::AreaName;
use crate::tasks::amendments::tests::{split_of_one, t, wide_terms};
use crate::tasks::amendments::{CandidateKind, Operation, RetrySubject};
use crate::tasks::delegation::{DelegatedOp, Delegation};

fn all_starters() -> Vec<Starter> {
    vec![
        Starter::Human,
        Starter::MainAgent,
        Starter::Unsupervised,
        Starter::AreaLead(AreaName::parse("backend").unwrap()),
        Starter::ReviewLead,
        Starter::ShortLived,
        Starter::System,
    ]
}

struct Case {
    starter: Starter,
    mode: MainMode,
    requested: u32,
    active: Option<u32>,
    achieved: bool,
    standing: DelegationStanding,
    terms: Delegation,
    change: ChangeFacts,
    usage: DelegationUsage,
    words: bool,
    paused: bool,
}

impl Case {
    /// Supervised main splits an unstarted task of a goal whose version 1 is approved with wide terms granted.
    fn granted() -> Self {
        Self {
            starter: Starter::MainAgent,
            mode: MainMode::Supervised,
            requested: 1,
            active: Some(1),
            achieved: false,
            standing: DelegationStanding::Granted,
            terms: wide_terms(),
            change: split_of_one(),
            usage: DelegationUsage::default(),
            words: false,
            paused: false,
        }
    }

    fn route(&self) -> Result<PlanRoute, FoldError> {
        plan_route(&RouteInput {
            starter: &self.starter,
            mode: self.mode,
            requested_version: self.requested,
            active_version: self.active,
            achieved: self.achieved,
            standing: self.standing,
            terms: Some(&self.terms),
            change: &self.change,
            usage: &self.usage,
            terminal_words: self.words,
            goal_paused: self.paused,
        })
    }

    fn refused(&self) -> FoldError {
        self.route().unwrap_err()
    }
}

fn human_route() -> PlanRoute {
    PlanRoute::Human {
        escalations: Vec::new(),
    }
}

#[test]
fn granted_terms_that_cover_the_change_route_it_as_delegated_in_both_modes() {
    let mut case = Case::granted();
    assert_eq!(case.route(), Ok(PlanRoute::Delegated));
    case.mode = MainMode::Personal;
    assert_eq!(case.route(), Ok(PlanRoute::Delegated));
    case.words = true;
    assert_eq!(case.route(), Ok(PlanRoute::Delegated));
}

#[test]
fn a_paused_goal_sends_a_covered_change_to_a_person() {
    let mut case = Case::granted();
    case.paused = true;
    let paused = vec![Escalation {
        reason: EscalationReason::GoalPaused,
        operation: None,
        task: None,
    }];
    assert_eq!(
        case.route(),
        Ok(PlanRoute::Human {
            escalations: paused.clone()
        })
    );
    case.mode = MainMode::Personal;
    let refused = case.refused();
    assert_eq!(refused.code(), codes::GOAL_PAUSED);
    let hint = refused.hint().unwrap_or_default();
    assert!(hint.contains("resume the goal"), "{hint}");
    case.words = true;
    assert_eq!(case.route(), Ok(PlanRoute::Terminal));
    // A change the delegation does not cover keeps its own reasons.
    case.mode = MainMode::Supervised;
    case.words = false;
    case.standing = DelegationStanding::Revoked;
    assert_eq!(case.route(), Ok(human_route()));
}

#[test]
fn the_actor_is_checked_first() {
    for starter in all_starters() {
        if starter == Starter::MainAgent {
            continue;
        }
        let mut case = Case::granted();
        case.starter = starter.clone();
        case.requested = 9;
        case.achieved = true;
        let error = case.refused();
        assert!(
            [codes::MAIN_AGENT_REQUIRED, codes::ORCHESTRATOR_REQUIRED].contains(&error.code()),
            "{starter:?}: {}",
            error.code()
        );
    }
}

#[test]
fn the_active_version_comes_before_achievement_and_both_before_the_change() {
    let mut case = Case::granted();
    case.requested = 2;
    case.achieved = true;
    case.change.subjects.get_mut(&t(1)).unwrap().live_claim = true;
    assert_eq!(case.refused().code(), codes::GOAL_NOT_APPROVED);
    case.active = None;
    case.requested = 1;
    assert_eq!(case.refused().code(), codes::GOAL_NOT_APPROVED);
    case.active = Some(1);
    assert_eq!(case.refused().code(), codes::MILESTONE_BLOCKED);
    case.achieved = false;
    assert_eq!(case.refused().code(), codes::AMENDMENT_TARGET_STARTED);
}

#[test]
fn a_started_target_refuses_on_every_route() {
    for (mode, words, standing) in [
        (MainMode::Supervised, false, DelegationStanding::Granted),
        (MainMode::Supervised, false, DelegationStanding::None),
        (MainMode::Personal, true, DelegationStanding::Granted),
        (MainMode::Personal, true, DelegationStanding::Revoked),
        (MainMode::Personal, false, DelegationStanding::Proposed),
    ] {
        let mut case = Case::granted();
        case.mode = mode;
        case.words = words;
        case.standing = standing;
        case.change.subjects.get_mut(&t(1)).unwrap().live_claim = true;
        let error = case.refused();
        assert_eq!(error.code(), codes::AMENDMENT_TARGET_STARTED);
        assert_eq!(
            error.hint(),
            Some(
                "ask the area lead to finish or stop the work; use back_to_todo with the user's words; then prepare again"
            )
        );
    }
}

#[test]
fn a_change_beyond_the_terms_goes_to_a_person_or_the_users_words() {
    let mut case = Case::granted();
    case.terms.operations.remove(&DelegatedOp::Split);
    let staged = case.route().unwrap();
    let PlanRoute::Human { escalations } = staged else {
        panic!("{staged:?}");
    };
    assert_eq!(
        escalations[0].reason,
        EscalationReason::OperationNotPermitted
    );
    case.mode = MainMode::Personal;
    let error = case.refused();
    assert_eq!(error.code(), codes::DELEGATION_EXCEEDED);
    assert_eq!(
        error.hint(),
        Some(
            "show the plan to the user and pass their words as approval, or ask for a new goal version"
        )
    );
    case.words = true;
    assert_eq!(case.route(), Ok(PlanRoute::Terminal));
}

#[test]
fn only_the_retry_limit_has_its_own_refusal() {
    let mut case = Case::granted();
    case.mode = MainMode::Personal;
    case.change = retry_change();
    case.usage.retries.insert(RetrySubject::Flow(t(1)), 1);
    let error = case.refused();
    assert_eq!(error.code(), codes::RETRY_LIMIT_REACHED);
    assert_eq!(
        error.hint(),
        Some("show the corrective plan to the user; the delegation allows no more retries")
    );
    case.mode = MainMode::Supervised;
    let PlanRoute::Human { escalations } = case.route().unwrap() else {
        panic!("staged");
    };
    assert_eq!(escalations.len(), 1);
    assert_eq!(escalations[0].reason, EscalationReason::RetryLimit);
}

fn retry_change() -> ChangeFacts {
    use crate::tasks::amendments::tests::{change, child, subject};
    use crate::tasks::amendments::{Failure, FailureFacts};
    let failure = Failure::Flow { feature: t(1) };
    let mut c = change(
        vec![Operation::Retry {
            failure: failure.clone(),
            task: "fix".to_owned(),
        }],
        vec![child("fix", 1)],
        vec![subject(1)],
    );
    c.failures.insert(
        failure,
        FailureFacts {
            latest: true,
            passed: false,
            work: None,
        },
    );
    c
}

#[test]
fn an_ended_delegation_stages_for_supervised_main_and_refuses_personal_main() {
    for standing in [
        DelegationStanding::Revoked,
        DelegationStanding::Expired,
        DelegationStanding::Superseded,
    ] {
        let mut case = Case::granted();
        case.standing = standing;
        assert_eq!(case.route(), Ok(human_route()), "{standing:?}");
        case.mode = MainMode::Personal;
        let error = case.refused();
        assert_eq!(error.code(), codes::DELEGATION_INACTIVE);
        assert_eq!(
            error.hint(),
            Some(
                "the delegation is withdrawn or expired; show the plan to the user and pass their words as approval, or ask for a new goal version with delegation terms"
            )
        );
        case.words = true;
        assert_eq!(case.route(), Ok(PlanRoute::Terminal));
    }
}

#[test]
fn without_a_delegation_planning_is_plan_by_plan() {
    for standing in [DelegationStanding::None, DelegationStanding::Proposed] {
        let mut case = Case::granted();
        case.standing = standing;
        assert_eq!(case.route(), Ok(human_route()));
        case.mode = MainMode::Personal;
        let error = case.refused();
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        let hint = match standing {
            DelegationStanding::Proposed => {
                "give the user's terminal approval for this exact plan, or ask the user to grant the goal's delegation with Grant delegation in Goals or with fld goal delegation grant"
            }
            _ => "give the user's terminal approval for this exact plan",
        };
        assert_eq!(error.hint(), Some(hint));
        case.words = true;
        assert_eq!(case.route(), Ok(PlanRoute::Terminal));
    }
}

#[test]
fn an_adoption_is_direct_under_a_standing_grant_or_the_users_words_and_staged_otherwise() {
    use crate::tasks::amendments::tests::{change, subject};
    let mut unowned = subject(9);
    unowned.owner = None;
    let mut adoption = change(vec![Operation::Adopt { task: t(9) }], vec![], vec![unowned]);
    adoption.kind = CandidateKind::Adoption;
    let paused = vec![Escalation {
        reason: EscalationReason::GoalPaused,
        operation: None,
        task: None,
    }];
    let mut narrow = wide_terms();
    narrow.operations = [DelegatedOp::Retry].into_iter().collect();
    for (mode, words, standing, goal_paused, want) in [
        (
            MainMode::Supervised,
            false,
            DelegationStanding::Granted,
            false,
            PlanRoute::Delegated,
        ),
        (
            MainMode::Personal,
            false,
            DelegationStanding::Granted,
            false,
            PlanRoute::Delegated,
        ),
        (
            MainMode::Personal,
            true,
            DelegationStanding::Granted,
            false,
            PlanRoute::Delegated,
        ),
        (
            MainMode::Supervised,
            false,
            DelegationStanding::Granted,
            true,
            PlanRoute::Human {
                escalations: paused.clone(),
            },
        ),
        (
            MainMode::Personal,
            true,
            DelegationStanding::Granted,
            true,
            PlanRoute::Terminal,
        ),
        (
            MainMode::Personal,
            false,
            DelegationStanding::Granted,
            true,
            PlanRoute::Human {
                escalations: paused.clone(),
            },
        ),
        (
            MainMode::Supervised,
            false,
            DelegationStanding::None,
            false,
            human_route(),
        ),
        (
            MainMode::Supervised,
            true,
            DelegationStanding::Revoked,
            false,
            human_route(),
        ),
        (
            MainMode::Supervised,
            false,
            DelegationStanding::Expired,
            false,
            human_route(),
        ),
        (
            MainMode::Personal,
            true,
            DelegationStanding::None,
            false,
            PlanRoute::Terminal,
        ),
        (
            MainMode::Personal,
            true,
            DelegationStanding::Revoked,
            false,
            PlanRoute::Terminal,
        ),
        (
            MainMode::Personal,
            false,
            DelegationStanding::None,
            false,
            human_route(),
        ),
        (
            MainMode::Personal,
            false,
            DelegationStanding::Expired,
            false,
            human_route(),
        ),
    ] {
        let mut case = Case::granted();
        case.change = adoption.clone();
        case.terms = narrow.clone();
        case.usage.revisions = narrow.limits.max_revisions;
        case.mode = mode;
        case.words = words;
        case.standing = standing;
        case.paused = goal_paused;
        assert_eq!(
            case.route(),
            Ok(want),
            "{mode:?} words {words} {standing:?} paused {goal_paused}"
        );
    }
    for starter in all_starters() {
        if starter == Starter::MainAgent {
            continue;
        }
        let mut case = Case::granted();
        case.change = adoption.clone();
        case.starter = starter.clone();
        let refused = case.refused();
        let denied = can_prepare_plan(&starter).unwrap_err();
        assert_eq!(refused.code(), denied.code(), "{starter:?}");
        assert_eq!(refused.hint(), Some(denied.hint()), "{starter:?}");
    }
}

#[test]
fn an_owned_task_refuses_an_adoption_with_the_step_of_main() {
    use crate::tasks::amendments::tests::{change, subject};
    let mut adoption = change(
        vec![Operation::Adopt { task: t(1) }],
        vec![],
        vec![subject(1)],
    );
    adoption.kind = CandidateKind::Adoption;
    let mut case = Case::granted();
    case.change = adoption.clone();
    let error = case.refused();
    assert_eq!(error.code(), codes::ADOPTION_CONFLICT);
    assert_eq!(error.hint(), Some("call get_adoption_preview again"));
    let unhinted = check_amendment(&adoption).remove(0);
    assert_eq!(unhinted.code(), codes::ADOPTION_CONFLICT);
    assert_eq!(unhinted.hint(), None, "the policy chooses the step");
    let human = with_actor_hint(unhinted, &Starter::Human);
    assert_eq!(human.hint(), Some("open a new adoption preview"));
}

#[test]
fn the_amendment_hints_depend_on_the_actor() {
    let main = "ask the area lead to finish or stop the work; use back_to_todo with the user's words; then prepare again";
    for starter in all_starters() {
        let started = amendment_hint(&starter, codes::AMENDMENT_TARGET_STARTED);
        let conflict = amendment_hint(&starter, codes::ADOPTION_CONFLICT);
        match starter {
            Starter::MainAgent => {
                assert_eq!(started, Some(main));
                assert_eq!(conflict, Some("call get_adoption_preview again"));
            }
            Starter::Human => {
                assert_eq!(
                    started,
                    Some("request changes; the target task has started")
                );
                assert_eq!(conflict, Some("open a new adoption preview"));
            }
            _ => {
                assert_eq!(started, None);
                assert_eq!(conflict, None);
            }
        }
        let closed = amendment_hint(&starter, codes::TASK_CLOSED);
        if starter == Starter::Human {
            assert_eq!(
                closed,
                Some("request changes; the milestone's work changed after main staged this change")
            );
        } else {
            assert_eq!(closed, None);
        }
    }
    let error = with_actor_hint(
        FoldError::new(codes::ADOPTION_CONFLICT, "owned").with_hint("old"),
        &Starter::Human,
    );
    assert_eq!(error.hint(), Some("open a new adoption preview"));
    let kept = with_actor_hint(
        FoldError::new(codes::TASK_CLOSED, "closed").with_hint("old"),
        &Starter::MainAgent,
    );
    assert_eq!(kept.hint(), Some("old"));
}

#[test]
fn only_a_person_grants_withdraws_or_decides_an_adoption_for_a_person() {
    type Check = fn(&Starter) -> Result<(), PolicyDenied>;
    let checks: [(Check, &str); 3] = [
        (
            can_grant_delegation,
            "ask a person to grant the delegation with Grant delegation in Goals or with fld goal delegation grant",
        ),
        (
            can_revoke_delegation,
            "ask a person to withdraw the delegation in Goals or with fld goal",
        ),
        (
            can_decide_adoption,
            "ask a person to decide the adoption in Goals or with fld goal adopt",
        ),
    ];
    for (check, main_hint) in checks {
        for starter in all_starters() {
            let result = check(&starter);
            let expected = match &starter {
                Starter::Human => {
                    assert_eq!(result, Ok(()));
                    continue;
                }
                Starter::MainAgent => main_hint,
                Starter::Unsupervised => "ask the main agent to ask a person in Goals",
                Starter::AreaLead(_) | Starter::ReviewLead => {
                    "call send_message to ask the main agent to ask a person in Goals"
                }
                Starter::ShortLived => super::super::workers::THROUGH_YOUR_LEAD,
                Starter::System => "a person decides in Goals or with fld goal",
            };
            let denied = result.unwrap_err();
            assert_eq!(denied.code(), codes::HUMAN_REQUIRED, "{starter:?}");
            assert_eq!(denied.hint(), expected, "{starter:?}");
        }
    }
}

#[test]
fn supervised_main_cannot_change_the_work_of_an_active_goal_without_a_decision() {
    for starter in all_starters() {
        for mode in [MainMode::Personal, MainMode::Supervised] {
            for owned in [false, true] {
                let result = can_change_goal_work(&starter, mode, owned);
                if starter == Starter::MainAgent && mode == MainMode::Supervised && owned {
                    let denied = result.unwrap_err();
                    assert_eq!(denied.code(), codes::PLAN_APPROVAL_REQUIRED);
                    assert_eq!(
                        denied.hint(),
                        "ask a person to make this change on the board or in the CLI"
                    );
                } else {
                    assert_eq!(result, Ok(()), "{starter:?} {mode:?} {owned}");
                }
            }
        }
    }
}

#[test]
fn every_escalation_has_a_step_for_each_actor_and_mode() {
    for starter in all_starters() {
        for mode in [MainMode::Personal, MainMode::Supervised] {
            for reason in EscalationReason::ALL {
                let hint = escalation_hint(&starter, mode, reason);
                assert!(!hint.is_empty());
                match (&starter, mode) {
                    (Starter::MainAgent, MainMode::Supervised) => {
                        assert!(
                            hint.ends_with("a person decides the staged change in Plan reviews"),
                            "{hint}"
                        );
                    }
                    (Starter::MainAgent, MainMode::Personal) => {
                        assert!(hint.contains("pass their words as approval"), "{hint}");
                    }
                    (Starter::Human, _) => assert!(hint.starts_with("approve the exact change")),
                    (Starter::ShortLived, _) => {
                        assert_eq!(hint, super::super::workers::THROUGH_YOUR_LEAD);
                    }
                    _ => assert!(hint.contains("main agent") || hint.contains("a person")),
                }
            }
        }
    }
    let reasons: std::collections::BTreeSet<&str> = EscalationReason::ALL
        .into_iter()
        .map(|r| escalation_hint(&Starter::MainAgent, MainMode::Supervised, r))
        .collect();
    assert_eq!(
        reasons.len(),
        EscalationReason::ALL.len(),
        "each reason says what is outside"
    );
}

#[test]
fn a_move_follows_the_route_of_an_adoption_for_each_actor() {
    let input = |mode, delegated, paused, words| TransferInput {
        mode,
        delegated,
        paused,
        words,
    };
    for starter in all_starters() {
        for mode in [MainMode::Personal, MainMode::Supervised] {
            for delegated in [false, true] {
                for paused in [false, true] {
                    for words in [false, true] {
                        let result =
                            transfer_route(&starter, input(mode, delegated, paused, words));
                        let at = format!("{starter:?} {mode:?} {delegated} {paused} {words}");
                        let (code, hint) = match (&starter, mode) {
                            (Starter::Human, _) => {
                                assert_eq!(result, Ok(TransferRoute::Human), "{at}");
                                continue;
                            }
                            (Starter::MainAgent, _) if delegated && !paused => {
                                assert_eq!(result, Ok(TransferRoute::Delegated), "{at}");
                                continue;
                            }
                            (Starter::MainAgent, MainMode::Personal) if words => {
                                assert_eq!(result, Ok(TransferRoute::Terminal), "{at}");
                                continue;
                            }
                            (Starter::MainAgent, MainMode::Personal) if paused => (
                                codes::GOAL_PAUSED,
                                "show the move to the user and pass their words as approval, or ask the user to resume the goal",
                            ),
                            (Starter::MainAgent, MainMode::Personal) => (
                                codes::INVALID_REQUEST,
                                "show the move to the user and pass their words as approval",
                            ),
                            (Starter::MainAgent, MainMode::Supervised) if paused => (
                                codes::GOAL_PAUSED,
                                "ask a person to move the task in Goals or with fld goal transfer, or to resume the goal",
                            ),
                            (Starter::MainAgent, MainMode::Supervised) => (
                                codes::HUMAN_REQUIRED,
                                "ask a person to move the task in Goals or with fld goal transfer, or to grant the goal's delegation",
                            ),
                            (Starter::Unsupervised, _) => (
                                codes::HUMAN_REQUIRED,
                                "ask the main agent to ask a person in Goals",
                            ),
                            (Starter::AreaLead(_) | Starter::ReviewLead, _) => (
                                codes::HUMAN_REQUIRED,
                                "call send_message to ask the main agent to ask a person in Goals",
                            ),
                            (Starter::ShortLived, _) => (
                                codes::HUMAN_REQUIRED,
                                super::super::workers::THROUGH_YOUR_LEAD,
                            ),
                            (Starter::System, _) => (
                                codes::HUMAN_REQUIRED,
                                "a person decides in Goals or with fld goal",
                            ),
                        };
                        let refused = result.unwrap_err();
                        assert_eq!(refused.code(), code, "{at}");
                        assert_eq!(refused.hint(), Some(hint), "{at}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_refused_move_names_the_step_of_who_moves_it() {
    let not_owned = FoldError::new(codes::INVALID_REQUEST, "no milestone owns T-4")
        .with_detail("reason", json!("not_owned"))
        .with_hint("person step");
    let achieved = FoldError::new(codes::MILESTONE_BLOCKED, "achieved")
        .with_detail("reason", json!("goal_achieved"))
        .with_hint("person step");
    let order = FoldError::new(codes::DEPENDENCY_CYCLE, "order").with_hint("person step");
    let closed = FoldError::new(codes::TASK_CLOSED, "done").with_hint("reopen it first");
    for starter in all_starters() {
        let main = starter == Starter::MainAgent;
        for (error, main_step) in [
            (
                not_owned.clone(),
                "adopt the task instead: call get_adoption_preview, then propose_replan with only adopt operations",
            ),
            (
                achieved.clone(),
                "draft a successor goal version with draft_goal, and move the task into its milestone once a person approves it",
            ),
            (
                order.clone(),
                "move the task into a milestone whose order fits the milestones of the tasks it needs and that need it",
            ),
            (closed.clone(), "reopen it first"),
        ] {
            let own = error.hint().map(str::to_owned);
            let hinted = transfer_step(&starter, error);
            let want = if main {
                Some(main_step)
            } else {
                own.as_deref()
            };
            assert_eq!(hinted.hint(), want, "{starter:?}");
        }
    }
}

fn any_standing() -> impl Strategy<Value = DelegationStanding> {
    prop::sample::select(DelegationStanding::ALL.to_vec())
}

proptest! {
    /// Only main publishes under a delegation, only a granted one, only when it covers the whole change, and never with a started target.
    #[test]
    fn delegated_needs_main_a_grant_full_cover_and_no_started_target(
        starter in prop::sample::select(all_starters()),
        personal in any::<bool>(),
        words in any::<bool>(),
        standing in any_standing(),
        claimed in any::<bool>(),
        split in any::<bool>(),
        revisions in 0u32..8,
    ) {
        let mut case = Case::granted();
        case.starter = starter.clone();
        case.mode = if personal { MainMode::Personal } else { MainMode::Supervised };
        case.words = words;
        case.standing = standing;
        case.change.subjects.get_mut(&t(1)).unwrap().live_claim = claimed;
        if !split {
            case.terms.operations.remove(&DelegatedOp::Split);
        }
        case.usage.revisions = revisions;
        let covers = split && revisions < case.terms.limits.max_revisions;
        match case.route() {
            Ok(PlanRoute::Delegated) => {
                prop_assert_eq!(starter, Starter::MainAgent);
                prop_assert_eq!(standing, DelegationStanding::Granted);
                prop_assert!(covers && !claimed);
            }
            Ok(PlanRoute::Terminal) => {
                prop_assert!(personal && words && !claimed);
            }
            Ok(PlanRoute::Human { escalations }) => {
                prop_assert!(!personal && !claimed);
                prop_assert_eq!(escalations.is_empty(), standing != DelegationStanding::Granted);
            }
            Err(error) => {
                prop_assert!(starter != Starter::MainAgent || claimed || (personal && !words));
                if starter == Starter::MainAgent && claimed {
                    prop_assert_eq!(error.code(), codes::AMENDMENT_TARGET_STARTED);
                }
            }
        }
    }
}

#[test]
fn a_boundary_names_who_may_authorize_it_for_each_actor() {
    use crate::tasks::amendments::Exposure;
    let mut case = Case::granted();
    case.change.exposure = Exposure {
        providers: ["together".to_owned()].into_iter().collect(),
        ..Exposure::default()
    };
    let PlanRoute::Human { escalations } = case.route().unwrap() else {
        panic!("a new provider is staged for a person");
    };
    assert_eq!(
        escalations.iter().map(|e| e.reason).collect::<Vec<_>>(),
        vec![EscalationReason::ProviderNotPermitted]
    );
    case.mode = MainMode::Personal;
    assert_eq!(case.refused().code(), codes::DELEGATION_EXCEEDED);
    case.words = true;
    assert_eq!(case.route(), Ok(PlanRoute::Terminal));
    for reason in EscalationReason::ALL
        .into_iter()
        .filter(|r| r.is_boundary())
    {
        for starter in all_starters() {
            for mode in [MainMode::Supervised, MainMode::Personal] {
                let hint = escalation_hint(&starter, mode, reason);
                let expected: &[&str] = match (&starter, mode) {
                    (Starter::Human, _) => &["only if you may authorize"],
                    (Starter::MainAgent, MainMode::Supervised) => {
                        &["the delegation", "a person decides the staged change"]
                    }
                    (Starter::MainAgent, MainMode::Personal) => {
                        &["the delegation", "pass their words as approval"]
                    }
                    (Starter::Unsupervised, _) => &["ask the main agent"],
                    (Starter::AreaLead(_) | Starter::ReviewLead, _) => &["call send_message"],
                    (Starter::ShortLived, _) => &[super::super::workers::THROUGH_YOUR_LEAD],
                    (Starter::System, _) => &["a person decides"],
                };
                for part in expected {
                    assert!(
                        hint.contains(part),
                        "{starter:?} {mode:?} {reason:?}: {hint}"
                    );
                }
            }
        }
    }
    assert!(
        escalation_hint(
            &Starter::MainAgent,
            MainMode::Supervised,
            EscalationReason::ProviderNotPermitted
        )
        .contains("a fallback model never stands in for it")
    );
}

#[test]
fn a_goal_model_of_an_unlisted_provider_names_a_step_for_each_actor() {
    for starter in all_starters() {
        for mode in [MainMode::Supervised, MainMode::Personal] {
            assert_eq!(
                can_set_goal_model(&starter, mode, true),
                Ok(()),
                "{starter:?}"
            );
            let result = can_set_goal_model(&starter, mode, false);
            let hint = match (&starter, mode) {
                (Starter::Human | Starter::System, _)
                | (Starter::MainAgent, MainMode::Personal) => {
                    assert_eq!(result, Ok(()), "{starter:?} {mode:?}");
                    continue;
                }
                (Starter::MainAgent, MainMode::Supervised) => "ask a person to set this model",
                (Starter::AreaLead(_), _) => "leave out model",
                (Starter::ReviewLead | Starter::Unsupervised, _) => "call send_message",
                (Starter::ShortLived, _) => super::super::workers::THROUGH_YOUR_LEAD,
            };
            let denied = result.unwrap_err();
            assert_eq!(denied.code, codes::DELEGATION_EXCEEDED);
            assert!(
                denied.hint.starts_with(hint),
                "{starter:?} {mode:?}: {}",
                denied.hint
            );
        }
    }
}

#[test]
fn an_area_change_beyond_a_goal_delegation_names_a_step_for_each_actor() {
    for reach in [
        AreaReach::Provider,
        AreaReach::Tool,
        AreaReach::LeadProvider,
    ] {
        for starter in all_starters() {
            for mode in [MainMode::Supervised, MainMode::Personal] {
                let result = can_widen_goal_area(&starter, mode, reach);
                let hint = match (&starter, mode, reach) {
                    (Starter::Human | Starter::System, _, _)
                    | (Starter::MainAgent, MainMode::Personal, _) => {
                        assert_eq!(result, Ok(()), "{starter:?} {mode:?} {reach:?}");
                        continue;
                    }
                    (Starter::MainAgent, MainMode::Supervised, AreaReach::Provider) => {
                        "ask a person to run `fld area set` with this model"
                    }
                    (Starter::MainAgent, MainMode::Supervised, AreaReach::Tool) => {
                        "ask a person to run `fld area set` with this server"
                    }
                    (Starter::MainAgent, MainMode::Supervised, AreaReach::LeadProvider) => {
                        "leave out model so the area's model runs"
                    }
                    (Starter::AreaLead(_) | Starter::ReviewLead | Starter::Unsupervised, _, _) => {
                        "call send_message"
                    }
                    (Starter::ShortLived, _, _) => super::super::workers::THROUGH_YOUR_LEAD,
                };
                let denied = result.unwrap_err();
                assert_eq!(denied.code, codes::DELEGATION_EXCEEDED);
                assert!(
                    denied.hint.starts_with(hint),
                    "{starter:?} {mode:?} {reach:?}: {}",
                    denied.hint
                );
            }
        }
    }
    assert_eq!(AreaReach::Provider.reason(), "area_provider");
    assert_eq!(AreaReach::Tool.reason(), "area_tool");
    assert_eq!(AreaReach::LeadProvider.reason(), "lead_provider");
}
