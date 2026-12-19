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
}
