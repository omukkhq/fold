use fold_core::Timestamp;
use fold_core::codes;
use fold_core::container::{
    ContainerFacts, FlowTestFact, FlowTestState, ItemFact, awaits_flow_test, completes_by_children,
    flow_test_state, ready_for_flow_test,
};
use proptest::prelude::*;

const KINDS: [ItemFact; 4] = [
    ItemFact::Step { ticked: false },
    ItemFact::Step { ticked: true },
    ItemFact::Linked { child_done: false },
    ItemFact::Linked { child_done: true },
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
        .filter(|item| matches!(item, ItemFact::Linked { child_done: false }))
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
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: true },
        ],
        ..ContainerFacts::default()
    };
    assert!(completes_by_children(&facts));
}

#[test]
fn ticked_steps_do_not_hold_the_parent_back() {
    let facts = ContainerFacts {
        items: vec![
            ItemFact::Step { ticked: true },
            ItemFact::Linked { child_done: true },
        ],
        ..ContainerFacts::default()
    };
    assert!(completes_by_children(&facts));
}

#[test]
fn an_unticked_step_keeps_the_parent_open() {
    let facts = ContainerFacts {
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Step { ticked: false },
        ],
        ..ContainerFacts::default()
    };
    assert!(!completes_by_children(&facts));
}

#[test]
fn one_unfinished_child_keeps_the_parent_open() {
    let facts = ContainerFacts {
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: false },
        ],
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
    let done = vec![ItemFact::Linked { child_done: true }];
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
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

/// A feature parent of two Done children, the newer completed at 100 ms, with `test` as its newest flow test.
#[cfg(test)]
fn feature(test: Option<FlowTestFact>) -> ContainerFacts {
    ContainerFacts {
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: true },
        ],
        feature: true,
        newest_child_completion: Some(at(100)),
        newest_flow_test: test,
        ..ContainerFacts::default()
    }
}

#[cfg(test)]
fn test_at(passed: bool, millis: i64) -> Option<FlowTestFact> {
    Some(FlowTestFact {
        passed,
        at: at(millis),
    })
}

#[test]
fn a_feature_parent_completes_only_after_a_pass_later_than_its_newest_child_completion() {
    for (case, test, completes) in [
        ("no test", None, false),
        ("a failed test", test_at(false, 200), false),
        (
            "a pass before the last child completion",
            test_at(true, 50),
            false,
        ),
        (
            "a pass at the same time as the last child completion",
            test_at(true, 100),
            false,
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
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: false },
        ],
        ..feature(pass)
    };
    let open_step = ContainerFacts {
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Step { ticked: false },
        ],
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
        vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: false },
        ],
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
        items: vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Step { ticked: false },
        ],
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
            "a pass at the same time as the last child completion",
            test_at(true, 100),
            FlowTestState::Ready,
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
        vec![
            ItemFact::Linked { child_done: true },
            ItemFact::Linked { child_done: false },
        ],
    ] {
        let facts = ContainerFacts {
            items,
            ..feature(test_at(true, 200))
        };
        assert_eq!(flow_test_state(&facts), None, "{facts:?}");
    }
}

#[test]
fn a_feature_parent_without_a_child_completion_counts_any_test() {
    let facts = ContainerFacts {
        newest_child_completion: None,
        ..feature(test_at(false, 0))
    };
    assert_eq!(flow_test_state(&facts), Some(FlowTestState::Failed));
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
        child in proptest::option::of(0i64..200),
        test in proptest::option::of((any::<bool>(), 0i64..200)),
    ) {
        let facts = ContainerFacts {
            items: item_lists(4).swap_remove(index),
            ever_had_workspace: bits & 1 != 0,
            completed: bits & 2 != 0,
            archived: bits & 4 != 0,
            human_task: bits & 8 != 0,
            feature: is_feature,
            newest_child_completion: child.map(at),
            newest_flow_test: test.map(|(passed, millis)| FlowTestFact { passed, at: at(millis) }),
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
    fn the_newest_test_decides_by_its_result_and_its_time(
        child in 0i64..1_000,
        test in proptest::option::of((any::<bool>(), 0i64..1_000)),
    ) {
        let facts = ContainerFacts {
            newest_child_completion: Some(at(child)),
            ..feature(test.map(|(passed, millis)| FlowTestFact { passed, at: at(millis) }))
        };
        let valid = test.is_some_and(|(passed, millis)| passed && millis > child);
        prop_assert_eq!(completes_by_children(&facts), valid);
        prop_assert_eq!(awaits_flow_test(&facts), !valid);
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
            ..feature(test.map(|(passed, millis)| FlowTestFact { passed, at: at(millis) }))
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
        prop_assert_eq!(completes, expected(&plain) && test.is_some_and(|(passed, millis)| passed && millis > 100));
    }
}
