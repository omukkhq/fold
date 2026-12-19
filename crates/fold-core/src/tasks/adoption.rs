use std::collections::{BTreeMap, BTreeSet};

use super::status::TaskStatus;
use crate::{AreaName, MilestoneId, TaskId};

/// One task of the project as an adoption preview sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptionFact {
    pub task: TaskId,
    pub status: TaskStatus,
    pub area: Option<AreaName>,
    pub parent: Option<TaskId>,
    pub feature: bool,
    /// A milestone owns the task, by its receipt or its adoption. A task of a stand-alone plan is not owned.
    pub owned: bool,
    pub archived: bool,
    pub open_proposal: bool,
    pub live_claim: bool,
}

/// Tasks that belong together: under one feature parent or one root parent, or joined by dependency edges. The flags are for the person who decides; none of them refuses the adoption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptionGroup {
    /// The feature parent or root parent the group hangs from, when one of its tasks has a parent.
    pub anchor: Option<TaskId>,
    pub tasks: Vec<TaskId>,
    pub mixed_areas: bool,
    pub open_proposals: Vec<TaskId>,
}

/// Groups the tasks a milestone could adopt. Owned and archived tasks are left out, but a task still groups under an owned or archived parent. Groups and their tasks are in task order.
pub fn suggest(tasks: &[AdoptionFact], edges: &[(TaskId, TaskId)]) -> Vec<AdoptionGroup> {
    let facts: BTreeMap<TaskId, &AdoptionFact> = tasks.iter().map(|f| (f.task, f)).collect();
    let eligible: BTreeSet<TaskId> = tasks
        .iter()
        .filter(|f| !f.owned && !f.archived)
        .map(|f| f.task)
        .collect();
    let mut sets = Sets::default();
    let mut anchors = BTreeMap::new();
    for &task in &eligible {
        let anchor = anchor_of(task, &facts);
        if let Some(anchor) = anchor {
            sets.union(task, anchor);
        }
        anchors.insert(task, anchor);
    }
    for (task, needs) in edges {
        if eligible.contains(task) && eligible.contains(needs) {
            sets.union(*task, *needs);
        }
    }
    let mut groups: BTreeMap<TaskId, Vec<TaskId>> = BTreeMap::new();
    for &task in &eligible {
        groups.entry(sets.find(task)).or_default().push(task);
    }
    let mut out: Vec<AdoptionGroup> = groups
        .into_values()
        .map(|members| {
            let areas: BTreeSet<Option<&AreaName>> =
                members.iter().map(|t| facts[t].area.as_ref()).collect();
            AdoptionGroup {
                anchor: members.iter().filter_map(|t| anchors[t]).min(),
                open_proposals: members
                    .iter()
                    .copied()
                    .filter(|t| facts[t].open_proposal)
                    .collect(),
                mixed_areas: areas.len() > 1,
                tasks: members,
            }
        })
        .collect();
    out.sort_by_key(|group| group.tasks[0]);
    out
}

/// The nearest feature parent above `task`, else its topmost parent. A parent cycle stops the walk where it closes.
fn anchor_of(task: TaskId, facts: &BTreeMap<TaskId, &AdoptionFact>) -> Option<TaskId> {
    let mut seen = BTreeSet::from([task]);
    let mut current = task;
    let mut top = None;
    while let Some(parent) = facts.get(&current).and_then(|f| f.parent) {
        if !seen.insert(parent) {
            break;
        }
        top = Some(parent);
        if facts.get(&parent).is_some_and(|f| f.feature) {
            break;
        }
        current = parent;
    }
    top
}

#[derive(Default)]
struct Sets(BTreeMap<TaskId, TaskId>);

impl Sets {
    fn find(&mut self, task: TaskId) -> TaskId {
        let mut root = task;
        while let Some(&up) = self.0.get(&root).filter(|up| **up != root) {
            root = up;
        }
        let mut current = task;
        while current != root {
            let next = self.0.insert(current, root).unwrap_or(root);
            current = next;
        }
        root
    }

    fn union(&mut self, a: TaskId, b: TaskId) {
        let (a, b) = (self.find(a), self.find(b));
        let (low, high) = if a <= b { (a, b) } else { (b, a) };
        self.0.insert(high, low);
    }
}

/// Names what a person saw in an adoption preview, so an adoption of tasks that changed since then, or into a milestone of a goal version approved since then, is refused.
pub fn preview_digest(
    milestone: MilestoneId,
    goal_version: u32,
    revision: u32,
    tasks: &[AdoptionFact],
) -> String {
    let mut sorted: Vec<&AdoptionFact> = tasks.iter().collect();
    sorted.sort_by_key(|f| f.task);
    let mut hash = blake3::Hasher::new_derive_key("fold adoption preview v2");
    hash.update(&milestone.number().to_le_bytes());
    hash.update(&goal_version.to_le_bytes());
    hash.update(&revision.to_le_bytes());
    hash.update(&(sorted.len() as u64).to_le_bytes());
    for fact in sorted {
        hash.update(&fact.task.number().to_le_bytes());
        let status = fact.status.as_str();
        hash.update(&(status.len() as u64).to_le_bytes());
        hash.update(status.as_bytes());
        let area = fact.area.as_ref().map_or("", AreaName::as_str);
        hash.update(&[u8::from(fact.area.is_some())]);
        hash.update(&(area.len() as u64).to_le_bytes());
        hash.update(area.as_bytes());
        hash.update(&fact.parent.map_or(0, TaskId::number).to_le_bytes());
        hash.update(&[
            u8::from(fact.feature),
            u8::from(fact.owned),
            u8::from(fact.archived),
            u8::from(fact.open_proposal),
            u8::from(fact.live_claim),
        ]);
    }
    hash.finalize().to_hex().to_string()
}

/// A request key for a person's adoption of `tasks` into `milestone` at `revision` that a retry of the same command gives again. Its length is fixed whatever the number of tasks, so it stays within the limit of a request key.
pub fn request_key(milestone: MilestoneId, revision: u32, tasks: &[TaskId]) -> String {
    let named: BTreeSet<TaskId> = tasks.iter().copied().collect();
    let mut hash = blake3::Hasher::new_derive_key("fold adoption request v1");
    hash.update(&milestone.number().to_le_bytes());
    hash.update(&revision.to_le_bytes());
    hash.update(&(named.len() as u64).to_le_bytes());
    for task in named {
        hash.update(&task.number().to_le_bytes());
    }
    let hex = hash.finalize().to_hex();
    format!("adopt:{milestone}:r{revision}:{}", &hex[..24])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn t(n: u32) -> TaskId {
        TaskId::from_number(n).unwrap()
    }

    fn fact(n: u32) -> AdoptionFact {
        AdoptionFact {
            task: t(n),
            status: TaskStatus::Todo,
            area: Some(AreaName::parse("backend").unwrap()),
            parent: None,
            feature: false,
            owned: false,
            archived: false,
            open_proposal: false,
            live_claim: false,
        }
    }

    #[test]
    fn tasks_group_by_feature_or_root_parent_and_by_edges() {
        let mut feature = fact(1);
        feature.feature = true;
        let mut child = fact(2);
        child.parent = Some(t(1));
        let mut grandchild = fact(3);
        grandchild.parent = Some(t(2));
        let mut frontend = fact(4);
        frontend.area = Some(AreaName::parse("frontend").unwrap());
        frontend.open_proposal = true;
        let lone = fact(5);
        let mut owned = fact(6);
        owned.owned = true;
        let mut archived = fact(7);
        archived.archived = true;
        let mut under_owned = fact(8);
        under_owned.parent = Some(t(6));
        let groups = suggest(
            &[
                feature,
                child,
                grandchild,
                frontend,
                lone,
                owned,
                archived,
                under_owned,
            ],
            &[(t(4), t(3)), (t(5), t(7)), (t(8), t(6))],
        );
        assert_eq!(
            groups,
            vec![
                AdoptionGroup {
                    anchor: Some(t(1)),
                    tasks: vec![t(1), t(2), t(3), t(4)],
                    mixed_areas: true,
                    open_proposals: vec![t(4)],
                },
                AdoptionGroup {
                    anchor: None,
                    tasks: vec![t(5)],
                    mixed_areas: false,
                    open_proposals: vec![],
                },
                AdoptionGroup {
                    anchor: Some(t(6)),
                    tasks: vec![t(8)],
                    mixed_areas: false,
                    open_proposals: vec![],
                },
            ]
        );
    }

    #[test]
    fn a_parent_cycle_ends_the_walk() {
        let mut a = fact(1);
        a.parent = Some(t(2));
        let mut b = fact(2);
        b.parent = Some(t(1));
        let groups = suggest(&[a, b], &[]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].tasks, vec![t(1), t(2)]);
    }

    #[test]
    fn the_preview_digest_is_pinned_for_fixed_facts() {
        assert_eq!(
            preview_digest(
                MilestoneId::from_number(3).unwrap(),
                1,
                1,
                &[fact(1), fact(2)]
            ),
            "54b847f394bcf188cb110f7efee30ca7c3542d369ef835b375af96340a327b75"
        );
    }

    #[test]
    fn the_preview_digest_sees_each_fact_and_not_the_order() {
        let base = vec![fact(1), fact(2)];
        let digest = preview_digest(MilestoneId::from_number(3).unwrap(), 1, 1, &base);
        let reversed: Vec<_> = base.iter().rev().cloned().collect();
        let milestone = MilestoneId::from_number(3).unwrap();
        assert_eq!(digest, preview_digest(milestone, 1, 1, &reversed));
        assert_ne!(digest, preview_digest(milestone, 1, 2, &base));
        assert_ne!(digest, preview_digest(milestone, 2, 1, &base));
        assert_ne!(
            digest,
            preview_digest(MilestoneId::from_number(4).unwrap(), 1, 1, &base)
        );
        let changes: [fn(&mut AdoptionFact); 7] = [
            |f| f.status = TaskStatus::InProgress,
            |f| f.area = None,
            |f| f.parent = Some(TaskId::from_number(9).unwrap()),
            |f| f.owned = true,
            |f| f.archived = true,
            |f| f.open_proposal = true,
            |f| f.live_claim = true,
        ];
        for change in changes {
            let mut changed = base.clone();
            change(&mut changed[1]);
            assert_ne!(digest, preview_digest(milestone, 1, 1, &changed));
        }
    }

    #[test]
    fn a_request_key_names_the_set_of_tasks_in_a_fixed_length() {
        let milestone = MilestoneId::from_number(4_294_967_295).unwrap();
        let many: Vec<TaskId> = (4_294_966_296..=4_294_967_295).map(t).collect();
        let key = request_key(milestone, u32::MAX, &many);
        assert!(key.len() <= 128, "{key}");
        assert!(crate::tasks::goals::check_request_key(&key).is_ok());
        let one = MilestoneId::from_number(2).unwrap();
        assert_eq!(
            request_key(one, 3, &[t(9), t(4)]),
            request_key(one, 3, &[t(4), t(9), t(4)])
        );
        assert_ne!(
            request_key(one, 3, &[t(4)]),
            request_key(one, 3, &[t(4), t(9)])
        );
        assert_ne!(request_key(one, 3, &[t(4)]), request_key(one, 4, &[t(4)]));
        assert!(request_key(one, 3, &[t(4)]).starts_with("adopt:MS-2:r3:"));
    }

    proptest! {
        #[test]
        fn every_eligible_task_is_in_exactly_one_group(
            parents in prop::collection::vec(prop::option::of(1u32..12), 1..12),
            flags in prop::collection::vec((any::<bool>(), any::<bool>(), any::<bool>()), 12),
            edges in prop::collection::vec((1u32..12, 1u32..12), 0..10),
        ) {
            let facts: Vec<AdoptionFact> = parents.iter().enumerate().map(|(i, parent)| {
                let mut f = fact(i as u32 + 1);
                f.parent = parent.map(t);
                (f.owned, f.archived, f.feature) = flags[i];
                f
            }).collect();
            let edges: Vec<(TaskId, TaskId)> = edges.into_iter().map(|(a, b)| (t(a), t(b))).collect();
            let groups = suggest(&facts, &edges);
            let mut seen = BTreeSet::new();
            for group in &groups {
                prop_assert!(!group.tasks.is_empty());
                prop_assert!(group.tasks.windows(2).all(|w| w[0] < w[1]));
                for task in &group.tasks {
                    prop_assert!(seen.insert(*task));
                }
            }
            let eligible: BTreeSet<TaskId> = facts.iter().filter(|f| !f.owned && !f.archived).map(|f| f.task).collect();
            prop_assert_eq!(seen, eligible);
            prop_assert!(groups.windows(2).all(|w| w[0].tasks[0] < w[1].tasks[0]));
        }
    }
}
