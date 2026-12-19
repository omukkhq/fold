use std::collections::{BTreeMap, BTreeSet};

use super::{PlanRef, PlannedTask};
use crate::{FoldError, MilestoneId, TaskId, codes};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Node<'a> {
    Start(MilestoneId),
    Finish(MilestoneId),
    Task(TaskId),
    New(&'a str),
}

/// Start and finish are distinct: a milestone depends on all its own work, but two tasks
/// of the same milestone need not depend on one another. A linked parent needs its child.
pub fn check_order(
    milestone: Option<MilestoneId>,
    plan: &[PlannedTask],
    existing: &[(TaskId, TaskId)],
    owners: &[(TaskId, MilestoneId)],
    prerequisites: &[(MilestoneId, MilestoneId)],
) -> Result<(), FoldError> {
    use Node::{Finish, New, Start, Task};
    if prerequisites.is_empty() {
        return Ok(());
    }
    let mut edges = BTreeMap::<Node<'_>, BTreeSet<Node<'_>>>::new();
    let mut needs = |a, b| {
        edges.entry(a).or_default().insert(b);
    };
    for &(task, dependency) in existing {
        needs(Task(task), Task(dependency));
    }
    for &(task, owner) in owners {
        needs(Finish(owner), Task(task));
        needs(Task(task), Start(owner));
    }
    for &(subject, prerequisite) in prerequisites {
        needs(Finish(subject), Start(subject));
        needs(Start(subject), Finish(prerequisite));
    }
    for task in plan {
        let node = New(&task.key);
        if let Some(owner) = milestone {
            needs(Finish(owner), node);
            needs(node, Start(owner));
        }
        for dependency in &task.needs {
            needs(node, reference(dependency));
        }
        if let Some(parent) = &task.parent {
            needs(reference(parent), node);
        }
    }
    let mut incoming = BTreeMap::<_, usize>::new();
    for (&from, targets) in &edges {
        incoming.entry(from).or_default();
        for &target in targets {
            *incoming.entry(target).or_default() += 1;
        }
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .filter_map(|(&node, &count)| (count == 0).then_some(node))
        .collect();
    while let Some(node) = ready.pop() {
        incoming.remove(&node);
        if let Some(targets) = edges.get(&node) {
            for target in targets {
                if let Some(count) = incoming.get_mut(target) {
                    *count -= 1;
                    if *count == 0 {
                        ready.push(*target);
                    }
                }
            }
        }
    }
    if incoming.is_empty() {
        return Ok(());
    }
    Err(FoldError::new(codes::DEPENDENCY_CYCLE, "task dependencies contradict milestone prerequisites")
        .with_hint("compare the plan's needs and parent links with the approved milestone order; remove the conflicting dependency"))
}

fn reference(value: &PlanRef) -> Node<'_> {
    match value {
        PlanRef::Existing(id) => Node::Task(*id),
        PlanRef::Key(key) => Node::New(key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TaskDescription, TaskKind, TaskTitle};

    #[test]
    fn an_unowned_bridge_can_close_a_cycle_only_visible_across_both_graphs() {
        let first = MilestoneId::from_number(1).unwrap();
        let next = MilestoneId::from_number(2).unwrap();
        let existing = TaskId::from_number(1).unwrap();
        let bridge = TaskId::from_number(2).unwrap();
        let mut task = PlannedTask {
            key: "new".into(),
            title: TaskTitle::parse("New work").unwrap(),
            description: TaskDescription::default(),
            kind: TaskKind::Proposal,
            labels: vec![],
            needs: vec![PlanRef::Existing(bridge)],
            parent: None,
            human_review: None,
            hold: None,
            checklist: vec![],
            main_approves: false,
            feature: false,
            expected_paths: Vec::new(),
        };
        let check = |task: &PlannedTask, edge, owner| {
            check_order(
                Some(first),
                std::slice::from_ref(task),
                &[edge],
                &[(existing, owner)],
                &[(next, first)],
            )
        };
        assert_eq!(
            check(&task, (bridge, existing), next).unwrap_err().code(),
            codes::DEPENDENCY_CYCLE
        );
        assert!(check(&task, (bridge, existing), first).is_ok());
        assert!(check(&task, (existing, bridge), next).is_ok());
        task.needs.clear();
        task.parent = Some(PlanRef::Existing(bridge));
        assert!(
            check_order(
                Some(next),
                &[task],
                &[(existing, bridge)],
                &[(existing, first)],
                &[(next, first)]
            )
            .is_err()
        );
    }

    use proptest::prelude::*;

    /// One new task of a plan: the existing tasks (by number) and new tasks (by index) it needs, and its parent.
    #[derive(Debug, Clone)]
    struct NewTask {
        needs: Vec<(bool, u32)>,
        parent: Option<(bool, u32)>,
    }

    #[derive(Debug, Clone)]
    struct Graphs {
        milestone: Option<u32>,
        plan: Vec<NewTask>,
        existing: Vec<(u32, u32)>,
        owners: Vec<(u32, u32)>,
        prerequisites: Vec<(u32, u32)>,
    }

    const TASKS: u32 = 5;
    const MILESTONES: u32 = 3;

    fn reference() -> impl Strategy<Value = (bool, u32)> {
        (any::<bool>(), 1..=TASKS)
    }

    fn graphs() -> impl Strategy<Value = Graphs> {
        let new_task = (
            prop::collection::vec(reference(), 0..3),
            prop::option::of(reference()),
        )
            .prop_map(|(needs, parent)| NewTask { needs, parent });
        (
            prop::option::of(1..=MILESTONES),
            prop::collection::vec(new_task, 0..4),
            prop::collection::vec((1..=TASKS, 1..=TASKS), 0..6),
            prop::collection::btree_map(1..=TASKS, 1..=MILESTONES, 0..5),
            prop::collection::vec((1..=MILESTONES, 1..=MILESTONES), 0..4),
        )
            .prop_map(
                |(milestone, plan, existing, owners, prerequisites)| Graphs {
                    milestone,
                    // A new task refers only to new tasks that exist.
                    plan: plan
                        .iter()
                        .map(|task| NewTask {
                            needs: task
                                .needs
                                .iter()
                                .copied()
                                .filter(|&(new, i)| !new || (i as usize) <= plan.len())
                                .collect(),
                            parent: task
                                .parent
                                .filter(|&(new, i)| !new || (i as usize) <= plan.len()),
                        })
                        .collect(),
                    // A task never needs itself, as the store refuses a self-edge.
                    existing: existing.into_iter().filter(|(a, b)| a != b).collect(),
                    owners: owners.into_iter().collect(),
                    prerequisites,
                },
            )
    }

    fn key(index: u32) -> String {
        format!("k{index}")
    }

    fn planned(graphs: &Graphs) -> Vec<PlannedTask> {
        let to_ref = |(new, i): (bool, u32)| {
            if new {
                PlanRef::Key(key(i))
            } else {
                PlanRef::Existing(TaskId::from_number(i).unwrap())
            }
        };
        graphs
            .plan
            .iter()
            .enumerate()
            .map(|(index, task)| PlannedTask {
                key: key(index as u32 + 1),
                title: TaskTitle::parse("Work").unwrap(),
                description: TaskDescription::default(),
                kind: TaskKind::Proposal,
                labels: vec![],
                needs: task.needs.iter().copied().map(to_ref).collect(),
                parent: task.parent.map(to_ref),
                human_review: None,
                hold: None,
                checklist: vec![],
                main_approves: false,
                feature: false,
                expected_paths: Vec::new(),
            })
            .collect()
    }

    /// An independent oracle: number every node, write each rule as a must-wait-for edge, close the relation with Floyd–Warshall and look for a node that waits for itself.
    fn oracle_cycle(graphs: &Graphs) -> bool {
        let tasks = TASKS as usize;
        let milestones = MILESTONES as usize;
        let news = graphs.plan.len();
        let task = |n: u32| n as usize - 1;
        let start = |m: u32| tasks + m as usize - 1;
        let finish = |m: u32| tasks + milestones + m as usize - 1;
        let new = |i: u32| tasks + 2 * milestones + i as usize - 1;
        let node = |(is_new, i): (bool, u32)| if is_new { new(i) } else { task(i) };
        let size = tasks + 2 * milestones + news;
        let mut waits = vec![vec![false; size]; size];
        for &(a, b) in &graphs.existing {
            waits[task(a)][task(b)] = true;
        }
        for &(t, m) in &graphs.owners {
            waits[finish(m)][task(t)] = true;
            waits[task(t)][start(m)] = true;
        }
        for &(m, needs) in &graphs.prerequisites {
            waits[finish(m)][start(m)] = true;
            waits[start(m)][finish(needs)] = true;
        }
        for (index, planned) in graphs.plan.iter().enumerate() {
            let me = new(index as u32 + 1);
            if let Some(m) = graphs.milestone {
                waits[finish(m)][me] = true;
                waits[me][start(m)] = true;
            }
            for &needed in &planned.needs {
                waits[me][node(needed)] = true;
            }
            if let Some(parent) = planned.parent {
                waits[node(parent)][me] = true;
            }
        }
        for via in 0..size {
            let through = waits[via].clone();
            for row in &mut waits {
                if row[via] {
                    for (cell, reach) in row.iter_mut().zip(&through) {
                        *cell |= reach;
                    }
                }
            }
        }
        (0..size).any(|n| waits[n][n])
    }

    proptest! {
        #[test]
        fn the_combined_graph_refuses_exactly_the_cycles_of_milestones_and_tasks_together(g in graphs()) {
            let plan = planned(&g);
            let id = |n: u32| TaskId::from_number(n).unwrap();
            let ms = |n: u32| MilestoneId::from_number(n).unwrap();
            let existing: Vec<_> = g.existing.iter().map(|&(a, b)| (id(a), id(b))).collect();
            let owners: Vec<_> = g.owners.iter().map(|&(t, m)| (id(t), ms(m))).collect();
            let prerequisites: Vec<_> = g.prerequisites.iter().map(|&(a, b)| (ms(a), ms(b))).collect();
            let result = check_order(g.milestone.map(ms), &plan, &existing, &owners, &prerequisites);
            if g.prerequisites.is_empty() {
                // Without a milestone order there is nothing to contradict; task cycles are the task commands' own refusal.
                prop_assert!(result.is_ok());
            } else {
                prop_assert_eq!(result.is_err(), oracle_cycle(&g), "{:?}", g);
                if let Err(error) = result {
                    prop_assert_eq!(error.code(), codes::DEPENDENCY_CYCLE);
                }
            }
        }
    }
}
