use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;
use crate::tasks::delegation::Limits;
use crate::tasks::{PlannedReview, TaskDescription, TaskTitle};
use crate::{LabelName, codes};

pub(crate) fn t(n: u32) -> TaskId {
    TaskId::from_number(n).unwrap()
}

pub(crate) fn ms(n: u32) -> MilestoneId {
    MilestoneId::from_number(n).unwrap()
}

pub(crate) fn area(name: &str) -> AreaName {
    AreaName::parse(name).unwrap()
}

/// A task the milestone `M-1` owns in area `backend`, not started.
pub(crate) fn subject(n: u32) -> SubjectFacts {
    SubjectFacts {
        task: t(n),
        owner: Some(ms(1)),
        area: Some(area("backend")),
        kind: TaskKind::Proposal,
        live_claim: false,
        ever_had_workspace: false,
        done: false,
        archived: false,
        human_review: false,
        hold: false,
        plain_unticked_steps: false,
        needs: Vec::new(),
        parent_feature: None,
    }
}

pub(crate) fn task(key: &str) -> PlannedTask {
    PlannedTask {
        key: key.to_owned(),
        title: TaskTitle::parse(key).unwrap(),
        description: TaskDescription::new(""),
        labels: vec![LabelName::parse("backend").unwrap()],
        kind: TaskKind::Proposal,
        needs: Vec::new(),
        parent: None,
        human_review: None,
        hold: None,
        checklist: Vec::new(),
        main_approves: false,
        feature: false,
        expected_paths: Vec::new(),
    }
}

pub(crate) fn child(key: &str, of: u32) -> PlannedTask {
    PlannedTask {
        parent: Some(PlanRef::Existing(t(of))),
        ..task(key)
    }
}

/// An amendment of milestone `M-1` at revision 1 that serves criterion `C1`.
pub(crate) fn change(
    operations: Vec<Operation>,
    plan: Vec<PlannedTask>,
    subjects: Vec<SubjectFacts>,
) -> ChangeFacts {
    ChangeFacts {
        kind: CandidateKind::Amendment,
        milestone: Some(ms(1)),
        expected_revision: 1,
        areas_of_new: plan.iter().map(|_| Some(area("backend"))).collect(),
        plan,
        models: BTreeMap::new(),
        operations,
        subjects: subjects.into_iter().map(|s| (s.task, s)).collect(),
        criteria: vec!["C1".to_owned()],
        milestone_criteria: ["C1".to_owned()].into_iter().collect(),
        failures: BTreeMap::new(),
        exposure: Exposure::default(),
    }
}

pub(crate) fn split_of_one() -> ChangeFacts {
    change(
        vec![Operation::Split {
            task: t(1),
            into: vec!["a".to_owned(), "b".to_owned()],
        }],
        vec![child("a", 1), child("b", 1)],
        vec![subject(1)],
    )
}

/// Every operation, publish included, in `backend`, for proposal tasks, with room to spare.
pub(crate) fn wide_terms() -> Delegation {
    Delegation {
        operations: DelegatedOp::ALL.into_iter().collect(),
        areas: ["backend".to_owned()].into_iter().collect(),
        kinds: ["proposal".to_owned()].into_iter().collect(),
        models: BTreeSet::new(),
        human_review_areas: BTreeSet::new(),
        allow_main_approves: false,
        limits: Limits {
            max_tasks_per_revision: 10,
            max_revisions: 5,
            max_retries: 1,
        },
        expires_at: None,
        providers: BTreeSet::new(),
        payers: BTreeSet::new(),
        max_spend_micro_usd: None,
        external_resources: BTreeSet::new(),
    }
}

fn reasons(change: &ChangeFacts) -> Vec<(String, String)> {
    check_amendment(change)
        .into_iter()
        .map(|e| {
            let reason = e
                .details()
                .and_then(|d| d.get("reason"))
                .and_then(|r| r.as_str())
                .unwrap_or_default()
                .to_owned();
            (e.code().to_owned(), reason)
        })
        .collect()
}

fn one(change: &ChangeFacts) -> (String, String) {
    let all = reasons(change);
    assert_eq!(all.len(), 1, "{all:?}");
    all.into_iter().next().unwrap()
}

fn invalid(reason: &str) -> (String, String) {
    (codes::INVALID_REQUEST.to_owned(), reason.to_owned())
}

fn code(code: &str) -> (String, String) {
    (code.to_owned(), String::new())
}

#[test]
fn each_operation_has_a_valid_shape() {
    assert!(check_amendment(&split_of_one()).is_empty());
    let order = change(
        vec![Operation::Order {
            task: t(1),
            after: t(2),
        }],
        vec![],
        vec![subject(1), subject(2)],
    );
    assert!(check_amendment(&order).is_empty());
    let new_prerequisite = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Key("first".to_owned()),
        }],
        vec![task("first")],
        vec![subject(1)],
    );
    assert!(check_amendment(&new_prerequisite).is_empty());
    let mut outside = subject(9);
    outside.owner = None;
    let existing_prerequisite = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Existing(t(9)),
        }],
        vec![],
        vec![subject(1), outside],
    );
    assert!(check_amendment(&existing_prerequisite).is_empty());
    let mut adoption = change(vec![Operation::Adopt { task: t(9) }], vec![], vec![]);
    adoption.kind = CandidateKind::Adoption;
    let mut unowned = subject(9);
    unowned.owner = None;
    unowned.done = true;
    unowned.live_claim = true;
    adoption.subjects.insert(t(9), unowned);
    assert!(
        check_amendment(&adoption).is_empty(),
        "an adoption keeps status, claims and history"
    );
}

#[test]
fn a_split_child_inherits_parent_area_kind_marks_and_needs() {
    let mut source = subject(1);
    source.human_review = true;
    source.hold = true;
    source.needs = vec![t(5)];
    let marked = |key: &str| PlannedTask {
        human_review: Some(PlannedReview {
            reviewer: None,
            reason: "look".to_owned(),
        }),
        hold: Some("wait".to_owned()),
        needs: vec![PlanRef::Existing(t(5))],
        ..child(key, 1)
    };
    let good = change(
        vec![Operation::Split {
            task: t(1),
            into: vec!["a".to_owned()],
        }],
        vec![marked("a")],
        vec![source.clone()],
    );
    assert!(check_amendment(&good).is_empty());
    type Break = fn(&mut ChangeFacts);
    let cases: [(Break, &str); 6] = [
        (|c| c.plan[0].parent = None, "child_parent"),
        (|c| c.areas_of_new[0] = Some(area("frontend")), "child_area"),
        (|c| c.plan[0].kind = TaskKind::Human, "child_kind"),
        (|c| c.plan[0].human_review = None, "child_marks"),
        (|c| c.plan[0].hold = None, "child_marks"),
        (|c| c.plan[0].needs.clear(), "child_needs"),
    ];
    for (breaks, reason) in cases {
        let mut bad = good.clone();
        breaks(&mut bad);
        assert_eq!(one(&bad), invalid(reason));
    }
}

#[test]
fn a_started_or_closed_target_is_refused_on_every_route() {
    for start in [
        |s: &mut SubjectFacts| s.live_claim = true,
        |s: &mut SubjectFacts| s.ever_had_workspace = true,
        |s: &mut SubjectFacts| s.done = true,
    ] {
        let mut split = split_of_one();
        start(split.subjects.get_mut(&t(1)).unwrap());
        assert_eq!(one(&split).0, codes::AMENDMENT_TARGET_STARTED);
        let mut order = change(
            vec![Operation::Order {
                task: t(1),
                after: t(2),
            }],
            vec![],
            vec![subject(1), subject(2)],
        );
        start(order.subjects.get_mut(&t(2)).unwrap());
        assert_eq!(one(&order).0, codes::AMENDMENT_TARGET_STARTED);
        let mut prerequisite = change(
            vec![Operation::AddPrerequisite {
                task: t(1),
                needs: PlanRef::Key("first".to_owned()),
            }],
            vec![task("first")],
            vec![subject(1)],
        );
        start(prerequisite.subjects.get_mut(&t(1)).unwrap());
        assert_eq!(one(&prerequisite).0, codes::AMENDMENT_TARGET_STARTED);
    }
    let mut archived = split_of_one();
    archived.subjects.get_mut(&t(1)).unwrap().archived = true;
    assert_eq!(one(&archived).0, codes::TASK_CLOSED);
    let mut steps = split_of_one();
    steps.subjects.get_mut(&t(1)).unwrap().plain_unticked_steps = true;
    assert_eq!(one(&steps), invalid("unticked_steps"));
}

#[test]
fn targets_must_belong_to_the_milestone() {
    let mut other = split_of_one();
    other.subjects.get_mut(&t(1)).unwrap().owner = Some(ms(2));
    assert_eq!(one(&other), invalid("target_outside_milestone"));
    let mut standalone = split_of_one();
    standalone.milestone = None;
    assert_eq!(one(&standalone), invalid("target_outside_milestone"));
    let mut missing = split_of_one();
    missing.subjects.clear();
    assert_eq!(one(&missing), code(codes::TASK_NOT_FOUND));
}

#[test]
fn every_new_task_is_named_by_exactly_one_operation() {
    let mut extra = split_of_one();
    extra.plan.push(task("loose"));
    extra.areas_of_new.push(Some(area("backend")));
    assert_eq!(one(&extra), invalid("unclassified"));
    let mut twice = split_of_one();
    twice.operations.push(Operation::Retry {
        failure: Failure::Criterion {
            key: "C1".to_owned(),
            evidence: 2,
        },
        task: "a".to_owned(),
    });
    twice.failures.insert(
        Failure::Criterion {
            key: "C1".to_owned(),
            evidence: 2,
        },
        FailureFacts {
            latest: true,
            passed: false,
            work: None,
        },
    );
    assert_eq!(one(&twice), invalid("key_in_several_operations"));
    let mut unknown = split_of_one();
    unknown.operations[0] = Operation::Split {
        task: t(1),
        into: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
    };
    assert_eq!(one(&unknown), invalid("unknown_key"));
    let mut repeated = split_of_one();
    repeated.plan.push(child("c", 1));
    repeated.areas_of_new.push(Some(area("backend")));
    repeated.operations.push(Operation::Split {
        task: t(1),
        into: vec!["c".to_owned()],
    });
    assert_eq!(one(&repeated), invalid("duplicate_split"));
    let empty = change(vec![], vec![], vec![]);
    assert_eq!(one(&empty), invalid("no_operations"));
}

#[test]
fn operations_fit_the_kind_of_revision() {
    let mut plan = split_of_one();
    plan.kind = CandidateKind::Plan;
    assert_eq!(one(&plan), invalid("operation_not_for_kind"));
    let mut adopt_in_amendment = change(vec![Operation::Adopt { task: t(9) }], vec![], vec![]);
    adopt_in_amendment.operations.push(Operation::Order {
        task: t(1),
        after: t(2),
    });
    adopt_in_amendment.subjects = [subject(1), subject(2)]
        .into_iter()
        .map(|s| (s.task, s))
        .collect();
    assert_eq!(one(&adopt_in_amendment), invalid("operation_not_for_kind"));
    let mut adoption = split_of_one();
    adoption.kind = CandidateKind::Adoption;
    let found = reasons(&adoption);
    assert!(found.contains(&invalid("operation_not_for_kind")));
    assert!(found.contains(&invalid("adoption_shape")));
    let mut owned = change(
        vec![Operation::Adopt { task: t(1) }],
        vec![],
        vec![subject(1)],
    );
    owned.kind = CandidateKind::Adoption;
    assert_eq!(one(&owned).0, codes::ADOPTION_CONFLICT);
    let mut free = subject(2);
    free.owner = None;
    let mut twice = change(
        vec![
            Operation::Adopt { task: t(2) },
            Operation::Adopt { task: t(2) },
        ],
        vec![],
        vec![free],
    );
    twice.kind = CandidateKind::Adoption;
    assert_eq!(one(&twice), invalid("adoption_shape"));
    twice.operations.pop();
    assert!(check_amendment(&twice).is_empty());
}

fn criterion_retry(work: Option<SubjectFacts>) -> ChangeFacts {
    let failure = Failure::Criterion {
        key: "C1".to_owned(),
        evidence: 3,
    };
    let mut c = change(
        vec![Operation::Retry {
            failure: failure.clone(),
            task: "fix".to_owned(),
        }],
        vec![task("fix")],
        work.clone().into_iter().collect(),
    );
    c.failures.insert(
        failure,
        FailureFacts {
            latest: true,
            passed: false,
            work: work.map(|w| w.task),
        },
    );
    c
}

#[test]
fn a_retry_answers_the_latest_failure_and_is_placed_with_the_failed_work() {
    assert!(check_amendment(&criterion_retry(None)).is_empty());
    assert!(check_amendment(&criterion_retry(Some(subject(4)))).is_empty());
    let mut elsewhere = criterion_retry(Some(subject(4)));
    elsewhere.areas_of_new[0] = Some(area("frontend"));
    assert_eq!(one(&elsewhere), invalid("corrective_placement"));
    let mut in_feature = subject(4);
    in_feature.parent_feature = Some(t(7));
    let mut loose = criterion_retry(Some(in_feature.clone()));
    assert_eq!(one(&loose), invalid("corrective_placement"));
    loose.plan[0].parent = Some(PlanRef::Existing(t(7)));
    assert!(check_amendment(&loose).is_empty());
    let mut passed = criterion_retry(None);
    passed.failures.values_mut().for_each(|f| f.passed = true);
    assert_eq!(one(&passed).0, codes::GOAL_EVIDENCE_STALE);
    let mut old = criterion_retry(None);
    old.failures.values_mut().for_each(|f| f.latest = false);
    assert_eq!(one(&old).0, codes::GOAL_EVIDENCE_STALE);
    let mut unknown = criterion_retry(None);
    unknown.failures.clear();
    assert_eq!(one(&unknown).0, codes::GOAL_EVIDENCE_STALE);
    let mut not_served = criterion_retry(None);
    not_served.criteria.clear();
    assert_eq!(one(&not_served), invalid("criterion_not_served"));
    let mut other_milestone = criterion_retry(None);
    other_milestone.milestone_criteria.clear();
    assert_eq!(
        one(&other_milestone),
        invalid("criterion_outside_milestone")
    );

    let failure = Failure::Flow { feature: t(7) };
    let mut feature = subject(7);
    feature.done = true;
    let mut flow = change(
        vec![Operation::Retry {
            failure: failure.clone(),
            task: "fix".to_owned(),
        }],
        vec![child("fix", 7)],
        vec![feature],
    );
    flow.failures.insert(
        failure,
        FailureFacts {
            latest: true,
            passed: false,
            work: None,
        },
    );
    assert!(
        check_amendment(&flow).is_empty(),
        "a done feature parent takes a corrective child"
    );
    let mut flat = flow.clone();
    flat.plan[0].parent = None;
    assert_eq!(one(&flat), invalid("corrective_placement"));
    let mut foreign = flow.clone();
    foreign.subjects.get_mut(&t(7)).unwrap().owner = None;
    assert_eq!(one(&foreign), invalid("target_outside_milestone"));
}

#[test]
fn order_and_prerequisites_refuse_self_edges_and_closed_tasks() {
    let selfish = change(
        vec![Operation::Order {
            task: t(1),
            after: t(1),
        }],
        vec![],
        vec![subject(1)],
    );
    assert_eq!(one(&selfish), invalid("self_order"));
    let selfish = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Existing(t(1)),
        }],
        vec![],
        vec![subject(1)],
    );
    assert_eq!(one(&selfish), invalid("self_order"));
    let mut closed = subject(9);
    closed.archived = true;
    let archived = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Existing(t(9)),
        }],
        vec![],
        vec![subject(1), closed],
    );
    assert_eq!(one(&archived).0, codes::TASK_CLOSED);
    let missing = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Existing(t(9)),
        }],
        vec![],
        vec![subject(1)],
    );
    assert_eq!(one(&missing).0, codes::TASK_NOT_FOUND);
}

fn escalations(
    d: &Delegation,
    change: &ChangeFacts,
    usage: &DelegationUsage,
) -> Vec<EscalationReason> {
    covered(d, change, usage)
        .into_iter()
        .map(|e| e.reason)
        .collect()
}

#[test]
fn wide_terms_cover_each_delegable_operation() {
    let usage = DelegationUsage::default();
    assert_eq!(escalations(&wide_terms(), &split_of_one(), &usage), vec![]);
    let mut first = split_of_one();
    first.kind = CandidateKind::Plan;
    first.operations.clear();
    first.expected_revision = 0;
    for task in &mut first.plan {
        task.parent = None;
    }
    assert_eq!(escalations(&wide_terms(), &first, &usage), vec![]);
    assert_eq!(
        escalations(&wide_terms(), &criterion_retry(None), &usage),
        vec![]
    );
}

#[test]
fn each_way_beyond_the_terms_escalates() {
    use EscalationReason as R;
    let usage = DelegationUsage::default();
    let terms = wide_terms();
    let check = |d: &Delegation, c: &ChangeFacts, u: &DelegationUsage, want: Vec<R>| {
        assert_eq!(escalations(d, c, u), want);
    };
    let mut no_split = terms.clone();
    no_split.operations.remove(&DelegatedOp::Split);
    check(
        &no_split,
        &split_of_one(),
        &usage,
        vec![R::OperationNotPermitted],
    );
    let mut later_plan = split_of_one();
    later_plan.kind = CandidateKind::Plan;
    later_plan.operations.clear();
    let mut under_existing = later_plan.clone();
    under_existing.expected_revision = 0;
    check(
        &terms,
        &under_existing,
        &usage,
        vec![R::ParentNotPermitted, R::ParentNotPermitted],
    );
    for task in &mut later_plan.plan {
        task.parent = None;
    }
    check(&terms, &later_plan, &usage, vec![R::AdditionalPlan]);
    let mut no_publish = terms.clone();
    no_publish.operations.remove(&DelegatedOp::Publish);
    later_plan.expected_revision = 0;
    check(
        &no_publish,
        &later_plan,
        &usage,
        vec![R::OperationNotPermitted],
    );
    let mut frontend = split_of_one();
    frontend.areas_of_new = vec![Some(area("frontend")), None];
    check(
        &terms,
        &frontend,
        &usage,
        vec![R::AreaNotPermitted, R::AreaNotPermitted],
    );
    let mut human = split_of_one();
    human.plan[1].kind = TaskKind::Human;
    check(&terms, &human, &usage, vec![R::KindNotPermitted]);
    let mut model = split_of_one();
    model.models.insert("a".to_owned(), "big".to_owned());
    check(&terms, &model, &usage, vec![R::ModelNotPermitted]);
    let mut listed = terms.clone();
    listed.models.insert("big".to_owned());
    check(&listed, &model, &usage, vec![]);
    let mut approves = split_of_one();
    approves.plan[0].main_approves = true;
    check(&terms, &approves, &usage, vec![R::MainApprovesNotPermitted]);
    let mut reviewed = terms.clone();
    reviewed.human_review_areas.insert("backend".to_owned());
    check(
        &reviewed,
        &split_of_one(),
        &usage,
        vec![R::ReviewObligationMissing, R::ReviewObligationMissing],
    );
    let mut small = terms.clone();
    small.limits.max_tasks_per_revision = 1;
    check(&small, &split_of_one(), &usage, vec![R::TaskLimit]);
    let used = DelegationUsage {
        revisions: 5,
        ..DelegationUsage::default()
    };
    check(&terms, &split_of_one(), &used, vec![R::RevisionLimit]);
    let retried = DelegationUsage {
        retries: [(RetrySubject::Criterion("C1".to_owned()), 1)]
            .into_iter()
            .collect(),
        ..DelegationUsage::default()
    };
    check(
        &terms,
        &criterion_retry(None),
        &retried,
        vec![R::RetryLimit],
    );
    let mut wide_criteria = split_of_one();
    wide_criteria.criteria.push("C2".to_owned());
    check(
        &terms,
        &wide_criteria,
        &usage,
        vec![R::CriterionOutsideMilestone],
    );
    let mut outside = subject(9);
    outside.owner = Some(ms(2));
    let foreign = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Existing(t(9)),
        }],
        vec![],
        vec![subject(1), outside],
    );
    check(&terms, &foreign, &usage, vec![R::TargetOutsideMilestone]);
    let mut standalone = split_of_one();
    standalone.milestone = None;
    check(&terms, &standalone, &usage, vec![R::StandalonePlan]);
    let mut loose = split_of_one();
    loose.plan.push(task("loose"));
    loose.areas_of_new.push(Some(area("backend")));
    check(&terms, &loose, &usage, vec![R::Unclassified]);
    let mut prerequisite_under = change(
        vec![Operation::AddPrerequisite {
            task: t(1),
            needs: PlanRef::Key("first".to_owned()),
        }],
        vec![child("first", 2)],
        vec![subject(1), subject(2)],
    );
    check(
        &terms,
        &prerequisite_under,
        &usage,
        vec![R::ParentNotPermitted],
    );
    prerequisite_under.plan[0].parent = Some(PlanRef::Existing(t(1)));
    check(
        &terms,
        &prerequisite_under,
        &usage,
        vec![R::ParentNotPermitted],
    );
    let mut feature = subject(4);
    feature.parent_feature = Some(t(7));
    let mut under_feature = criterion_retry(Some(feature));
    under_feature.plan[0].parent = Some(PlanRef::Existing(t(7)));
    check(&terms, &under_feature, &usage, vec![]);
    under_feature.plan[0].parent = Some(PlanRef::Existing(t(4)));
    check(&terms, &under_feature, &usage, vec![R::ParentNotPermitted]);
    let mut adoption = change(vec![Operation::Adopt { task: t(9) }], vec![], vec![]);
    adoption.kind = CandidateKind::Adoption;
    check(&terms, &adoption, &usage, vec![]);
    adoption.operations.clear();
    check(&terms, &adoption, &usage, vec![R::OperationNotPermitted]);
}

#[test]
fn a_standing_grant_covers_an_adoption_inside_its_boundaries() {
    use EscalationReason as R;
    let mut adoption = change(vec![Operation::Adopt { task: t(9) }], vec![], vec![]);
    adoption.kind = CandidateKind::Adoption;
    let mut narrow = wide_terms();
    narrow.operations = [DelegatedOp::Retry].into_iter().collect();
    narrow.areas.clear();
    let spent = DelegationUsage {
        revisions: narrow.limits.max_revisions,
        ..DelegationUsage::default()
    };
    assert_eq!(escalations(&narrow, &adoption, &spent), vec![]);
    let mut elsewhere = adoption.clone();
    elsewhere.criteria = vec!["C9".to_owned()];
    assert_eq!(
        escalations(&narrow, &elsewhere, &spent),
        vec![R::CriterionOutsideMilestone]
    );
    let mut bringing = adoption;
    bringing.exposure.providers.insert("together".to_owned());
    assert_eq!(
        escalations(&narrow, &bringing, &spent),
        vec![R::ProviderNotPermitted]
    );
}

#[test]
fn the_retries_of_one_change_count_together() {
    let mut twice = criterion_retry(None);
    twice.plan.push(task("fix2"));
    twice.areas_of_new.push(Some(area("backend")));
    twice.operations.push(Operation::Retry {
        failure: Failure::Criterion {
            key: "C1".to_owned(),
            evidence: 3,
        },
        task: "fix2".to_owned(),
    });
    let found = covered(&wide_terms(), &twice, &DelegationUsage::default());
    assert_eq!(
        found,
        vec![Escalation {
            reason: EscalationReason::RetryLimit,
            operation: Some(2),
            task: None,
        }]
    );
}

fn any_operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        (1u32..4).prop_map(|n| Operation::Split {
            task: t(n),
            into: vec![format!("k{n}")],
        }),
        (1u32..4, 1u32..4).prop_map(|(a, b)| Operation::Order {
            task: t(a),
            after: t(b),
        }),
        (1u32..4).prop_map(|n| Operation::AddPrerequisite {
            task: t(n),
            needs: PlanRef::Key(format!("p{n}")),
        }),
        (1u32..4).prop_map(|n| Operation::Retry {
            failure: Failure::Flow { feature: t(n) },
            task: format!("r{n}"),
        }),
        (1u32..4).prop_map(|n| Operation::Adopt { task: t(n) }),
    ]
}

proptest! {
    /// No change escalates for nothing, and each operation the terms do not permit is named at its own position.
    #[test]
    fn covered_names_every_operation_outside_the_terms(
        operations in prop::collection::vec(any_operation(), 0..6),
        permitted in prop::collection::btree_set(prop::sample::select(DelegatedOp::ALL.to_vec()), 1..6),
    ) {
        let mut keys: Vec<PlannedTask> = Vec::new();
        for op in &operations {
            for key in op.new_keys() {
                if !keys.iter().any(|k| k.key == key) {
                    keys.push(task(key));
                }
            }
        }
        let mut c = change(operations.clone(), keys, (1..4).map(subject).collect());
        c.failures = (1..4)
            .map(|n| (Failure::Flow { feature: t(n) }, FailureFacts { latest: true, passed: false, work: None }))
            .collect();
        let mut d = wide_terms();
        d.operations = permitted;
        d.limits.max_retries = 20;
        let found = covered(&d, &c, &DelegationUsage::default());
        for (index, op) in operations.iter().enumerate() {
            let denied = !op.delegated_op().is_some_and(|o| d.permits(o));
            let named = found.iter().any(|e| e.reason == EscalationReason::OperationNotPermitted && e.operation == Some(index + 1));
            prop_assert_eq!(denied, named);
        }
        let mut wider = d.clone();
        wider.operations = DelegatedOp::ALL.into_iter().collect();
        let left = covered(&wider, &c, &DelegationUsage::default());
        let only_adoptions = left.iter().all(|e| {
            e.reason != EscalationReason::OperationNotPermitted
                || matches!(c.operations[e.operation.unwrap() - 1], Operation::Adopt { .. })
        });
        prop_assert!(only_adoptions);
    }

    /// A started target refuses whatever else the change does.
    #[test]
    fn a_live_claim_on_any_target_always_refuses(
        operations in prop::collection::vec(any_operation(), 1..6),
        claimed in 1u32..4,
    ) {
        let targets: BTreeSet<TaskId> = operations.iter().filter_map(|op| match op {
            Operation::Split { task, .. } | Operation::AddPrerequisite { task, .. } => Some(*task),
            Operation::Order { task, after } if task != after => Some(if *task == t(claimed) { *task } else { *after }),
            _ => None,
        }).collect();
        prop_assume!(targets.contains(&t(claimed)));
        let mut keys: Vec<PlannedTask> = Vec::new();
        for op in &operations {
            for key in op.new_keys() {
                if !keys.iter().any(|k| k.key == key) {
                    keys.push(task(key));
                }
            }
        }
        let mut c = change(operations, keys, (1..4).map(subject).collect());
        c.subjects.get_mut(&t(claimed)).unwrap().live_claim = true;
        let found = check_amendment(&c);
        prop_assert!(found.iter().any(|e| e.code() == codes::AMENDMENT_TARGET_STARTED));
    }
}

#[test]
fn a_new_provider_payer_spend_or_external_resource_always_escalates() {
    use EscalationReason as R;
    let usage = DelegationUsage::default();
    let reasons = |terms: &Delegation, change: &ChangeFacts, usage: &DelegationUsage| {
        covered(terms, change, usage)
            .into_iter()
            .map(|e| e.reason)
            .collect::<Vec<_>>()
    };
    let terms = wide_terms();
    // A model in the omp form names its provider, even when the model itself is listed.
    let mut model = split_of_one();
    model
        .models
        .insert("a".to_owned(), "openai-codex/gpt-5".to_owned());
    let mut listed = terms.clone();
    listed.models.insert("openai-codex/gpt-5".to_owned());
    assert_eq!(
        reasons(&listed, &model, &usage),
        vec![R::ProviderNotPermitted]
    );
    listed.providers.insert("openai-codex".to_owned());
    assert_eq!(reasons(&listed, &model, &usage), vec![]);
    // A Claude Code alias names no provider of its own: the role's provider runs it.
    let mut alias = split_of_one();
    alias.models.insert("a".to_owned(), "sonnet".to_owned());
    let mut sonnet = terms.clone();
    sonnet.models.insert("sonnet".to_owned());
    assert_eq!(reasons(&sonnet, &alias, &usage), vec![]);
    let mut declared = split_of_one();
    declared.exposure = Exposure {
        providers: ["together".to_owned()].into_iter().collect(),
        payers: ["work".to_owned()].into_iter().collect(),
        spend_micro_usd: Some(2_000_000),
        external_resources: ["hosted queue".to_owned()].into_iter().collect(),
    };
    assert_eq!(
        reasons(&terms, &declared, &usage),
        vec![
            R::ProviderNotPermitted,
            R::PayerNotPermitted,
            R::SpendCeiling,
            R::ExternalResourceNotPermitted,
        ]
    );
    let mut bounded = terms.clone();
    bounded.providers.insert("together".to_owned());
    bounded.payers.insert("work".to_owned());
    bounded.max_spend_micro_usd = Some(3_000_000);
    bounded.external_resources.insert("hosted queue".to_owned());
    assert_eq!(reasons(&bounded, &declared, &usage), vec![]);
    // The ceiling counts what earlier delegated revisions declared.
    let spent = DelegationUsage {
        spend_micro_usd: 1_000_001,
        ..DelegationUsage::default()
    };
    assert_eq!(reasons(&bounded, &declared, &spent), vec![R::SpendCeiling]);
    let exact = DelegationUsage {
        spend_micro_usd: 1_000_000,
        ..DelegationUsage::default()
    };
    assert_eq!(reasons(&bounded, &declared, &exact), vec![]);
    assert!(R::ALL.iter().filter(|r| r.is_boundary()).count() == 4);
}

#[test]
fn an_exposure_checks_each_name_and_amount() {
    let good = Exposure {
        providers: ["openai-codex".to_owned()].into_iter().collect(),
        payers: ["work".to_owned()].into_iter().collect(),
        spend_micro_usd: Some(1),
        external_resources: ["bucket".to_owned()].into_iter().collect(),
    };
    assert_eq!(good.check(), Ok(()));
    assert!(Exposure::default().is_empty());
    assert!(!good.is_empty());
    let field = |e: Exposure| e.check().unwrap_err().details().unwrap()["field"].clone();
    let mut bad = good.clone();
    bad.providers.insert("Open AI".to_owned());
    assert_eq!(field(bad), "exposure.providers");
    let mut bad = good.clone();
    bad.payers.insert("Work".to_owned());
    assert_eq!(field(bad), "exposure.payers");
    let mut bad = good.clone();
    bad.spend_micro_usd = Some(0);
    assert_eq!(field(bad), "exposure.spend_micro_usd");
    let mut bad = good.clone();
    bad.external_resources.insert(" ".to_owned());
    assert_eq!(field(bad), "exposure.external_resources");
}
