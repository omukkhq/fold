use fold_core::codes;
use fold_core::tasks::goals::{
    CriterionDraft, GoalDecision, GoalDraft, MilestoneDraft, ProofKind, check_request_key,
};
use proptest::prelude::*;
use serde_json::json;

fn draft() -> GoalDraft {
    GoalDraft {
        outcome: "Save offline edits once".into(),
        rationale: String::new(),
        constraints: vec![],
        exclusions: vec![],
        criteria: vec![],
        milestones: vec![],
        delegation: None,
    }
}

fn milestone(key: &str) -> MilestoneDraft {
    MilestoneDraft {
        key: key.into(),
        outcome: "Recover edits on restart".into(),
        criteria: vec![],
        needs: vec![],
    }
}

fn criterion(key: &str) -> CriterionDraft {
    CriterionDraft {
        key: key.into(),
        required: true,
        proof: ProofKind::Flow,
        expect: "Two reconnects produce one saved issue".into(),
        target: String::new(),
    }
}

#[test]
fn a_draft_can_be_incomplete_but_cannot_have_a_blank_outcome_or_expectation() {
    let mut goal = draft();
    goal.validate().unwrap();
    goal.outcome = " \n".into();
    assert!(goal.validate().is_err());
    goal = draft();
    goal.criteria.push(criterion("C1"));
    goal.validate().unwrap();
    goal.criteria[0].expect = "\t".into();
    assert!(goal.validate().is_err());
    goal = draft();
    goal.milestones.push(milestone("recover"));
    goal.validate().unwrap();
    goal.milestones[0].outcome = "\u{2003}".into();
    assert!(goal.validate().is_err());
}

#[test]
fn submission_needs_a_required_criterion_and_a_milestone_but_not_one_link_per_criterion() {
    let mut goal = draft();
    goal.criteria.push(criterion("whole"));
    assert_eq!(
        goal.check_submission().unwrap_err().details().unwrap()["field"],
        "milestones"
    );
    goal.milestones = vec![milestone("save"), milestone("restore")];
    goal.criteria[0].required = false;
    assert_eq!(
        goal.check_submission().unwrap_err().details().unwrap()["field"],
        "criteria"
    );
    goal.criteria[0].required = true;
    goal.criteria.push(criterion("shared"));
    for milestone in &mut goal.milestones {
        milestone.criteria.push("shared".into());
    }
    goal.validate().unwrap();
    goal.check_submission().unwrap();
}

#[test]
fn returning_a_goal_requires_an_explanation_and_only_string_actions_are_valid() {
    assert!(GoalDecision::Approve.check_reason(None).is_ok());
    assert!(
        GoalDecision::Return
            .check_reason(Some("Define recovery"))
            .is_ok()
    );
    for reason in [None, Some(""), Some("\n\u{2003}"), Some("reason\0hidden")] {
        assert_eq!(
            GoalDecision::Return
                .check_reason(reason)
                .unwrap_err()
                .code(),
            codes::INVALID_REQUEST
        );
    }
    assert_eq!(
        serde_json::from_value::<GoalDecision>(json!("return")).unwrap(),
        GoalDecision::Return
    );
    for action in [json!("activate"), json!({"approve":null})] {
        assert!(serde_json::from_value::<GoalDecision>(action).is_err());
    }
}

#[test]
fn unknown_fields_and_unsupported_proofs_do_not_disappear_on_input() {
    let mut goal = draft();
    goal.criteria.push(criterion("C1"));
    goal.milestones.push(milestone("recover"));
    let data = serde_json::to_value(&goal).unwrap();
    assert_eq!(data["criteria"][0]["proof"], "flow");
    assert_eq!(
        serde_json::from_value::<GoalDraft>(data.clone()).unwrap(),
        goal
    );
    for pointer in ["", "/criteria/0", "/milestones/0"] {
        let mut bad = data.clone();
        bad.pointer_mut(pointer).unwrap()["approved"] = json!(true);
        assert!(serde_json::from_value::<GoalDraft>(bad).is_err());
    }
    for proof in [json!("model"), json!({"human": null})] {
        let mut bad = data.clone();
        bad["criteria"][0]["proof"] = proof;
        assert!(serde_json::from_value::<GoalDraft>(bad).is_err());
    }
}

#[test]
fn request_keys_use_character_limits_and_are_not_silently_normalized() {
    assert!(check_request_key("a").is_ok());
    assert!(check_request_key("draft 1").is_ok());
    assert!(check_request_key(&"é".repeat(128)).is_ok());
    for key in [
        "",
        " ",
        " a",
        "a ",
        "a\nb",
        "a\0b",
        "a\u{0080}b",
        &"é".repeat(129),
    ] {
        let error = check_request_key(key).unwrap_err();
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        assert_eq!(error.details().unwrap()["field"], "request_key");
    }
}

#[test]
fn distinct_keys_are_case_sensitive_and_links_can_be_shared() {
    let mut goal = draft();
    goal.criteria = vec![criterion("C1"), criterion("c1")];
    goal.milestones = vec![milestone("save"), milestone("Save"), milestone("recover")];
    for milestone in &mut goal.milestones[..2] {
        milestone.criteria = vec!["c1".into(), "C1".into()];
        milestone.needs = vec!["recover".into()];
    }
    goal.validate().unwrap();
    goal.criteria.push(criterion("c1"));
    let error = goal.validate().unwrap_err();
    assert_eq!(error.details().unwrap()["reason"], "duplicate_key");
    goal.criteria.pop();
    goal.milestones.push(milestone("save"));
    let error = goal.validate().unwrap_err();
    assert_eq!(error.details().unwrap()["reason"], "duplicate_key");
}

#[test]
fn a_cycle_reports_the_closing_link_without_copying_input_into_the_error() {
    let mut goal = draft();
    goal.milestones = vec![
        milestone("recover"),
        milestone("sync"),
        milestone("display"),
    ];
    goal.milestones[0].needs.push("sync".into());
    goal.milestones[1].needs.push("display".into());
    goal.milestones[2].needs.push("recover".into());
    let error = goal.validate().unwrap_err();
    assert_eq!(error.code(), codes::INVALID_REQUEST);
    let details = error.details().unwrap();
    assert_eq!(details["field"], "milestones.needs");
    assert_eq!(details["reason"], "cycle");
    assert_eq!(details["position"], 3);
    assert_eq!(details["item"], 1);
    assert!(!format!("{error:?}").contains("recover"));
}

const NODES: usize = 10;

proptest! {
    #[test]
    fn criterion_and_milestone_keys_use_the_same_alphabet_and_limit(
        (key, expected) in prop_oneof![
            ("[A-Za-z][A-Za-z0-9_-]{0,63}", Just(true)),
            ("[A-Za-z][A-Za-z0-9_-]{63}", Just(true)),
            ("[A-Za-z][A-Za-z0-9_-]{64}", Just(false)),
            ("[0-9_-][A-Za-z0-9_-]{0,5}", Just(false)),
            ("[A-Za-z][ .é/][A-Za-z0-9_-]{0,5}", Just(false)),
            Just((String::new(), false)),
        ]
    ) {
        let mut goal = draft();
        goal.criteria.push(criterion(&key));
        prop_assert_eq!(goal.validate().is_ok(), expected);
        goal.criteria.clear();
        goal.milestones.push(milestone(&key));
        prop_assert_eq!(goal.validate().is_ok(), expected);
    }

    #[test]
    fn references_use_the_right_list_and_cannot_repeat(
        criteria in prop::collection::vec(0..4usize, 0..5),
        needs in prop::collection::vec(0..4usize, 0..5),
    ) {
        let names = ["C1", "C2", "first", "second"];
        let mut goal = draft();
        goal.criteria = vec![criterion("C1"), criterion("C2")];
        goal.milestones = vec![milestone("last"), milestone("first"), milestone("second")];
        goal.milestones[0].criteria = criteria.iter().map(|&i| names[i].into()).collect();
        prop_assert_eq!(goal.validate().is_ok(), matches!(&criteria[..], [] | [0] | [1] | [0, 1] | [1, 0]));
        goal.milestones[0].criteria.clear();
        goal.milestones[0].needs = needs.iter().map(|&i| names[i].into()).collect();
        prop_assert_eq!(goal.validate().is_ok(), matches!(&needs[..], [] | [2] | [3] | [2, 3] | [3, 2]));
    }

    #[test]
    fn milestone_dependencies_pass_exactly_when_no_milestone_reaches_itself(
        edges in prop::collection::btree_set((0..NODES, 0..NODES), 0..=2 * NODES),
    ) {
        let mut goal = draft();
        goal.milestones = (0..NODES).map(|i| milestone(&format!("M{i}"))).collect();
        let mut reachable = [0u16; NODES];
        for (from, to) in edges {
            goal.milestones[from].needs.push(format!("M{to}"));
            reachable[from] |= 1 << to;
        }
        // Transitive closure, independent of the order in which the validator visits prerequisites.
        for via in 0..NODES {
            let through = reachable[via];
            for row in &mut reachable {
                if *row & (1 << via) != 0 {
                    *row |= through;
                }
            }
        }
        let cyclic = reachable.iter().enumerate().any(|(i, row)| row & (1 << i) != 0);
        let checked = goal.validate();
        prop_assert_eq!(checked.is_err(), cyclic);
        if let Ok(checked) = checked {
            let mut seen = std::collections::BTreeSet::new();
            for item in checked.dependents_first() {
                prop_assert!(item.needs.iter().all(|key| !seen.contains(key)));
                seen.insert(&item.key);
            }
            prop_assert_eq!(seen.len(), NODES);
        }
        goal.milestones.reverse();
        prop_assert_eq!(goal.validate().is_err(), cyclic);
    }
}

#[test]
fn an_approval_of_terms_names_them_and_a_plain_approval_never_grants_them() {
    use fold_core::tasks::goals::GoalDecisionAction as Action;
    let digest = "a".repeat(64);
    let with = |digest: &str| Action::ApproveWithDelegation {
        digest: digest.to_owned(),
    };
    let reason = |action: Action, terms: Option<&str>| {
        let error = action.check_choice(terms).unwrap_err();
        (error.code(), error.details().unwrap()["reason"].clone())
    };
    assert_eq!(
        reason(Action::Approve, Some(&digest)),
        (codes::INVALID_REQUEST, json!("delegation_choice_required"))
    );
    assert_eq!(
        reason(with(&digest), None),
        (codes::INVALID_REQUEST, json!("no_delegation"))
    );
    assert_eq!(
        reason(with(&"b".repeat(64)), Some(&digest)),
        (codes::GOAL_VERSION_STALE, json!("delegation_changed"))
    );
    for (action, terms) in [
        (Action::Approve, None),
        (with(&digest), Some(digest.as_str())),
        (Action::ApproveWithoutDelegation, Some(digest.as_str())),
        (Action::ApproveWithoutDelegation, None),
        (Action::Return, Some(digest.as_str())),
    ] {
        assert_eq!(action.check_choice(terms), Ok(()), "{action:?}");
    }
    for (action, decision, name) in [
        (Action::Approve, GoalDecision::Approve, "approve"),
        (
            with(&digest),
            GoalDecision::Approve,
            "approve_with_delegation",
        ),
        (
            Action::ApproveWithoutDelegation,
            GoalDecision::Approve,
            "approve_without_delegation",
        ),
        (Action::Return, GoalDecision::Return, "return"),
    ] {
        assert_eq!((action.decision(), action.as_str()), (decision, name));
    }
    assert_eq!(Action::from(GoalDecision::Return), Action::Return);
    assert_eq!(Action::from(GoalDecision::Approve), Action::Approve);
}
