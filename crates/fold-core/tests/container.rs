use fold_core::container::{
    ChildCompletion, ContainerFacts, FlowOriginFact, FlowTestFact, FlowTestState, ItemFact,
    StaleFlowOrigin, awaits_flow_test, completes_by_children, flow_test_state, ready_for_flow_test,
    stale_flow_origin,
};
use fold_core::{RevisionId, codes};
use proptest::prelude::*;

const OPEN: ItemFact = ItemFact::Linked {
    child_done: false,
    completion: None,
};
const DONE: ItemFact = child(100, None);

const fn child(order: i64, revision: Option<RevisionId>) -> ItemFact {
    ItemFact::Linked {
        child_done: true,
        completion: Some(ChildCompletion { order, revision }),
    }
}

const KINDS: [ItemFact; 4] = [
    ItemFact::Step { ticked: false },
    ItemFact::Step { ticked: true },
    OPEN,
    DONE,
];

/// Every item list of up to `max` items over the four kinds, in every order.
#[cfg(test)]
fn item_lists(max: usize) -> Vec<Vec<ItemFact>> {
    let mut lists = vec![Vec::new()];
    let mut frontier = vec![Vec::new()];
    for _ in 0..max {
        let mut next = Vec::new();
        for list in &frontier {
            for kind in KINDS {
                let mut longer: Vec<ItemFact> = list.clone();
                longer.push(kind);
                next.push(longer);
            }
        }
        lists.extend(next.iter().cloned());
        frontier = next;
    }
    lists
}

/// The rule written as counts, independent of the implementation's single pass.
#[cfg(test)]
fn expected(facts: &ContainerFacts) -> bool {
    let linked = facts
        .items
        .iter()
        .filter(|item| matches!(item, ItemFact::Linked { .. }))
        .count();
    let open_steps = facts
        .items
        .iter()
        .filter(|item| matches!(item, ItemFact::Step { ticked: false }))
        .count();
    let open_children = facts
        .items
        .iter()
        .filter(|item| {
            matches!(
                item,
                ItemFact::Linked {
                    child_done: false,
                    ..
                }
            )
        })
        .count();
    linked > 0
        && open_steps == 0
        && open_children == 0
        && !facts.ever_had_workspace
        && !facts.completed
        && !facts.archived
        && !facts.human_task
}

#[test]
fn every_combination_of_items_workspace_and_closure_matches_the_rule() {
    let mut checked = 0;
    let mut completing = 0;
    for items in item_lists(4) {
        for bits in 0..16u8 {
            let facts = ContainerFacts {
                items: items.clone(),
                ever_had_workspace: bits & 1 != 0,
                completed: bits & 2 != 0,
                archived: bits & 4 != 0,
                human_task: bits & 8 != 0,
                ..ContainerFacts::default()
            };
            let result = completes_by_children(&facts);
            assert_eq!(result, expected(&facts), "{facts:?}");
            assert!(!awaits_flow_test(&facts), "{facts:?}");
            checked += 1;
            completing += usize::from(result);
        }
    }
    // 1 + 4 + 16 + 64 + 256 item lists, each with the sixteen flag combinations.
    assert_eq!(checked, 341 * 16);
    assert!(completing > 0);
}

#[test]
fn linked_children_all_done_complete_the_parent() {
    let facts = ContainerFacts {
        items: vec![DONE, DONE],
        ..ContainerFacts::default()
    };
    assert!(completes_by_children(&facts));
}

#[test]
fn ticked_steps_do_not_hold_the_parent_back() {
    let facts = ContainerFacts {
        items: vec![ItemFact::Step { ticked: true }, DONE],
        ..ContainerFacts::default()
    };
    assert!(completes_by_children(&facts));
}

#[test]
fn an_unticked_step_keeps_the_parent_open() {
    let facts = ContainerFacts {
        items: vec![DONE, ItemFact::Step { ticked: false }],
        ..ContainerFacts::default()
    };
    assert!(!completes_by_children(&facts));
}

#[test]
fn one_unfinished_child_keeps_the_parent_open() {
    let facts = ContainerFacts {
        items: vec![DONE, OPEN],
        ..ContainerFacts::default()
    };
    assert!(!completes_by_children(&facts));
}

#[test]
fn plain_steps_alone_never_complete() {
    for items in [vec![], vec![ItemFact::Step { ticked: true }]] {
        let facts = ContainerFacts {
            items,
            ..ContainerFacts::default()
        };
        assert!(!completes_by_children(&facts));
    }
}

#[test]
fn a_workspace_completion_archive_or_human_kind_turns_the_rule_off() {
    let done = vec![DONE];
    for facts in [
        ContainerFacts {
            items: done.clone(),
            ever_had_workspace: true,
            ..ContainerFacts::default()
        },
        ContainerFacts {
            items: done.clone(),
            completed: true,
            ..ContainerFacts::default()
        },
        ContainerFacts {
            items: done.clone(),
            archived: true,
            ..ContainerFacts::default()
        },
        ContainerFacts {
            items: done,
            human_task: true,
            ..ContainerFacts::default()
        },
    ] {
        assert!(!completes_by_children(&facts), "{facts:?}");
    }
}

#[cfg(test)]
fn feature(test: Option<FlowTestFact>) -> ContainerFacts {
    ContainerFacts {
        items: vec![child(50, None), DONE],
        feature: true,
        newest_flow_test: test,
        ..ContainerFacts::default()
    }
}

#[cfg(test)]
fn origin(boundary: i64) -> FlowOriginFact {
    FlowOriginFact {
        order: 2,
        revision: RevisionId::GENESIS,
        completion: Some(boundary),
    }
}

#[cfg(test)]
fn test_at(passed: bool, boundary: i64) -> Option<FlowTestFact> {
    Some(FlowTestFact {
        passed,
        origin: Some(origin(boundary)),
    })
}

#[test]
fn a_pass_must_cover_the_current_completion_of_every_child() {
    for (case, test, completes) in [
        ("no test", None, false),
        ("a failed test", test_at(false, 200), false),
        (
            "a pass before the last child completion",
            test_at(true, 50),
            false,
        ),
        (
            "a pass that includes the last child completion exactly",
            test_at(true, 100),
            true,
        ),
        ("a valid pass", test_at(true, 101), true),
    ] {
        let facts = feature(test);
        assert_eq!(completes_by_children(&facts), completes, "{case}");
        assert_eq!(awaits_flow_test(&facts), !completes, "{case}");
        assert!(ready_for_flow_test(&facts).is_ok(), "{case}");
    }
}

#[test]
fn a_feature_parent_with_open_work_neither_completes_nor_awaits_a_flow_test() {
    let pass = test_at(true, 200);
    let open_child = ContainerFacts {
        items: vec![DONE, OPEN],
        ..feature(pass)
    };
    let open_step = ContainerFacts {
        items: vec![DONE, ItemFact::Step { ticked: false }],
        ..feature(pass)
    };
    let completed = ContainerFacts {
        completed: true,
        ..feature(None)
    };
    let archived = ContainerFacts {
        archived: true,
        ..feature(None)
    };
    for facts in [open_child, open_step, completed, archived] {
        assert!(!completes_by_children(&facts), "{facts:?}");
        assert!(!awaits_flow_test(&facts), "{facts:?}");
    }
}

#[test]
fn a_task_that_is_no_feature_parent_ignores_flow_tests() {
    for test in [None, test_at(false, 200), test_at(true, 50)] {
        let facts = ContainerFacts {
            feature: false,
            ..feature(test)
        };
        assert!(completes_by_children(&facts));
        assert!(!awaits_flow_test(&facts));
    }
}

#[test]
fn a_flow_test_is_recorded_only_on_a_feature_parent_whose_children_are_all_done() {
    let plain = ContainerFacts {
        feature: false,
        ..feature(None)
    };
    let refused = ready_for_flow_test(&plain).unwrap_err();
    assert_eq!(refused.code(), codes::TASK_NOT_FEATURE_PARENT);
    assert!(refused.hint().unwrap_or_default().contains("get_task"));
    for items in [
        vec![],
        vec![ItemFact::Step { ticked: true }],
        vec![DONE, OPEN],
    ] {
        let facts = ContainerFacts {
            items,
            ..feature(None)
        };
        let refused = ready_for_flow_test(&facts).unwrap_err();
        assert_eq!(
            refused.code(),
            codes::FEATURE_CHILDREN_NOT_DONE,
            "{facts:?}"
        );
        assert!(refused.hint().unwrap_or_default().contains("ready to test"));
    }
    let with_open_step = ContainerFacts {
        items: vec![DONE, ItemFact::Step { ticked: false }],
        ..feature(None)
    };
    assert!(ready_for_flow_test(&with_open_step).is_ok());
}

#[test]
fn the_flow_test_state_of_a_feature_parent_follows_its_newest_test() {
    for (case, test, state) in [
        ("no test", None, FlowTestState::Ready),
        ("a failed test", test_at(false, 200), FlowTestState::Failed),
        (
            "a pass before the last child completion",
            test_at(true, 50),
            FlowTestState::Ready,
        ),
        (
            "a failure before the last child completion",
            test_at(false, 50),
            FlowTestState::Ready,
        ),
        (
            "a pass that includes the last child completion exactly",
            test_at(true, 100),
            FlowTestState::Passed,
        ),
        ("a valid pass", test_at(true, 101), FlowTestState::Passed),
    ] {
        assert_eq!(flow_test_state(&feature(test)), Some(state), "{case}");
    }
}

#[test]
fn a_task_without_a_flow_test_state_is_no_feature_parent_or_has_open_work() {
    let plain = ContainerFacts {
        feature: false,
        ..feature(test_at(true, 200))
    };
    assert_eq!(flow_test_state(&plain), None);
    for items in [
        vec![],
        vec![ItemFact::Step { ticked: true }],
        vec![DONE, OPEN],
    ] {
        let facts = ContainerFacts {
            items,
            ..feature(test_at(true, 200))
        };
        assert_eq!(flow_test_state(&facts), None, "{facts:?}");
    }
}

#[test]
fn a_missing_target_or_unverified_child_cannot_certify_the_parent() {
    for passed in [false, true] {
        let legacy = feature(Some(FlowTestFact {
            passed,
            origin: None,
        }));
        assert_eq!(flow_test_state(&legacy), Some(FlowTestState::Ready));
        let unknown = ContainerFacts {
            items: vec![
                DONE,
                ItemFact::Linked {
                    child_done: true,
                    completion: None,
                },
            ],
            ..feature(test_at(passed, 101))
        };
        assert_eq!(flow_test_state(&unknown), Some(FlowTestState::Ready));
        assert_eq!(
            stale_flow_origin(&unknown, origin(101)),
            Some(StaleFlowOrigin::ChildrenChanged)
        );
    }
}

#[test]
fn a_newer_non_code_completion_does_not_hide_an_untested_integration() {
    let r120 = RevisionId::from_number(120).unwrap();
    let r121 = RevisionId::from_number(121).unwrap();
    let capture = FlowOriginFact {
        revision: r120,
        ..origin(100)
    };
    let mut facts = ContainerFacts {
        items: vec![child(50, Some(r120)), child(80, Some(r121)), DONE],
        ..feature(Some(FlowTestFact {
            passed: true,
            origin: Some(capture),
        }))
    };
    assert_eq!(facts.child_boundary(), Some(100));
    assert_eq!(
        stale_flow_origin(&facts, capture),
        Some(StaleFlowOrigin::ChildrenChanged)
    );
    assert_eq!(flow_test_state(&facts), Some(FlowTestState::Ready));
    let fresh = FlowOriginFact {
        revision: r121,
        ..capture
    };
    assert_eq!(stale_flow_origin(&facts, fresh), None);
    facts.newest_flow_test = Some(FlowTestFact {
        passed: true,
        origin: Some(fresh),
    });
    assert!(completes_by_children(&facts));
    facts.items.push(child(101, Some(r121)));
    assert_eq!(
        stale_flow_origin(&facts, fresh),
        Some(StaleFlowOrigin::ChildrenChanged)
    );
    assert!(awaits_flow_test(&facts));
}

#[test]
fn a_late_report_cannot_replace_a_newer_verdict_on_the_same_work() {
    for passed in [false, true] {
        let facts = feature(test_at(passed, 100));
        let early = FlowOriginFact {
            order: 1,
            ..origin(100)
        };
        let later = FlowOriginFact {
            order: 3,
            ..origin(100)
        };
        assert_eq!(
            stale_flow_origin(&facts, early),
            Some(StaleFlowOrigin::NewerTest)
        );
        assert_eq!(stale_flow_origin(&facts, later), None);
        let empty = FlowOriginFact {
            completion: None,
            ..later
        };
        assert_eq!(
            stale_flow_origin(&facts, empty),
            Some(StaleFlowOrigin::ChildrenChanged)
        );
    }
}

#[test]
fn a_done_feature_parent_shows_the_state_of_its_tests_but_awaits_none() {
    for (case, test, state) in [
        ("no test", None, FlowTestState::Ready),
        ("a failed test", test_at(false, 200), FlowTestState::Failed),
        ("a valid pass", test_at(true, 200), FlowTestState::Passed),
    ] {
        let facts = ContainerFacts {
            completed: true,
            ..feature(test)
        };
        assert_eq!(flow_test_state(&facts), Some(state), "{case}");
        assert!(!awaits_flow_test(&facts), "{case}");
    }
}

proptest! {
    #[test]
    fn the_flow_test_state_agrees_with_the_gate_and_the_test_permission(
        index in 0usize..341,
        bits in 0u8..16,
        is_feature in any::<bool>(),
        test in proptest::option::of((any::<bool>(), 0i64..200)),
    ) {
        let facts = ContainerFacts {
            items: item_lists(4).swap_remove(index),
            ever_had_workspace: bits & 1 != 0,
            completed: bits & 2 != 0,
            archived: bits & 4 != 0,
            human_task: bits & 8 != 0,
            feature: is_feature,
            newest_child_completion: None,
            newest_flow_test: test.and_then(|(passed, boundary)| test_at(passed, boundary)),
        };
        let state = flow_test_state(&facts);
        prop_assert_eq!(state.is_some(), ready_for_flow_test(&facts).is_ok());
        if is_feature && completes_by_children(&ContainerFacts { feature: false, ..facts.clone() }) {
            prop_assert_eq!(awaits_flow_test(&facts), state != Some(FlowTestState::Passed));
            prop_assert_eq!(completes_by_children(&facts), state == Some(FlowTestState::Passed));
        } else if is_feature {
            prop_assert!(!awaits_flow_test(&facts));
            prop_assert!(!completes_by_children(&facts));
        }
        if !is_feature {
            prop_assert_eq!(state, None);
        }
    }

    #[test]
    fn coverage_agrees_with_both_boundaries_in_every_child_order(
        children in prop::collection::vec((1i64..100, proptest::option::of(0u32..100)), 1..10),
        last in 1i64..100,
        tested in 0u32..100,
        passed in any::<bool>(),
    ) {
        let origin = FlowOriginFact { revision: RevisionId::from_number(tested).unwrap(), ..origin(last) };
        let mut facts = ContainerFacts {
            items: children.iter().map(|&(order, rev)| child(order, rev.and_then(RevisionId::from_number))).collect(),
            ..feature(Some(FlowTestFact { passed, origin: Some(origin) }))
        };
        let covered = children.iter().all(|&(order, rev)| order <= last && rev.is_none_or(|r| r <= tested));
        for _ in 0..2 {
            prop_assert_eq!(stale_flow_origin(&facts, origin).is_none(), covered);
            prop_assert_eq!(completes_by_children(&facts), covered && passed);
            prop_assert_eq!(awaits_flow_test(&facts), !(covered && passed));
            facts.items.reverse();
        }
    }

    #[test]
    fn a_feature_parent_completes_only_where_a_plain_parent_does_and_otherwise_awaits_its_test(
        index in 0usize..341,
        bits in 0u8..16,
        test in proptest::option::of((any::<bool>(), 0i64..200)),
    ) {
        let items = item_lists(4).swap_remove(index);
        let feature_facts = ContainerFacts {
            items,
            ever_had_workspace: bits & 1 != 0,
            completed: bits & 2 != 0,
            archived: bits & 4 != 0,
            human_task: bits & 8 != 0,
            ..feature(test.and_then(|(passed, boundary)| test_at(passed, boundary)))
        };
        let plain = ContainerFacts {
            feature: false,
            ..feature_facts.clone()
        };
        prop_assert_eq!(completes_by_children(&plain), expected(&plain));
        prop_assert!(!awaits_flow_test(&plain));
        let completes = completes_by_children(&feature_facts);
        let awaits = awaits_flow_test(&feature_facts);
        prop_assert!(!(completes && awaits));
        prop_assert_eq!(completes || awaits, completes_by_children(&plain));
        prop_assert_eq!(completes, expected(&plain) && test.is_some_and(|(passed, boundary)| passed && boundary >= 100));
    }
}
