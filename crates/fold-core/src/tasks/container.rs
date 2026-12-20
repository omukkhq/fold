use crate::RevisionId;
use crate::error::{FoldError, codes};
use crate::time::Timestamp;

/// A linked item counts by its child's state, not by its tick. A flow test also needs the current, unreversed completion that made that child Done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemFact {
    Step {
        ticked: bool,
    },
    Linked {
        child_done: bool,
        completion: Option<ChildCompletion>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildCompletion {
    /// Position in the project's completion history, independent of the clock.
    pub order: i64,
    /// The revision the integration made. Human, checked and child-completed tasks have none.
    pub revision: Option<RevisionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowOriginFact {
    /// Position among captures, including copies not yet placed.
    pub order: i64,
    pub revision: RevisionId,
    /// Last completion visible at capture, or none if the project had no completions.
    pub completion: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowTestFact {
    pub passed: bool,
    /// A historical result without a recorded target cannot certify any work.
    pub origin: Option<FlowOriginFact>,
}

/// The stored facts that decide whether a task completes by its children.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerFacts {
    /// Every item of every checklist of the task.
    pub items: Vec<ItemFact>,
    /// A task workspace of the task exists in any state. Work done in the task itself must reach main through its own proposal, so such a task never completes by the rule.
    pub ever_had_workspace: bool,
    /// A completion record exists.
    pub completed: bool,
    pub archived: bool,
    /// The task is a human task, which only a person marks Done, so it never completes by the rule.
    pub human_task: bool,
    /// The task is a feature parent: its acceptance is a whole user flow, so it completes by its children only after a flow test passed.
    pub feature: bool,
    /// When the wait for a test began, for display only. Capture and completion order decide freshness.
    pub newest_child_completion: Option<Timestamp>,
    /// The newest flow test of the task, `None` when it has none.
    pub newest_flow_test: Option<FlowTestFact>,
}

impl ContainerFacts {
    /// The last child completion the ready-to-test notice answers.
    pub fn child_boundary(&self) -> Option<i64> {
        self.items
            .iter()
            .filter_map(|item| match item {
                ItemFact::Linked { completion, .. } => completion.map(|c| c.order),
                ItemFact::Step { .. } => None,
            })
            .max()
    }
}

/// At least one linked item, and every linked child is Done.
fn children_done(items: &[ItemFact]) -> bool {
    let mut linked = false;
    for item in items {
        match *item {
            ItemFact::Linked {
                child_done: false, ..
            } => return false,
            ItemFact::Linked {
                child_done: true, ..
            } => linked = true,
            ItemFact::Step { .. } => {}
        }
    }
    linked
}

/// Every condition of the container rule except the flow test of a feature parent.
fn children_finished(facts: &ContainerFacts) -> bool {
    !(facts.completed || facts.archived || facts.ever_had_workspace || facts.human_task)
        && facts
            .items
            .iter()
            .all(|item| *item != ItemFact::Step { ticked: false })
        && children_done(&facts.items)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleFlowOrigin {
    NewerTest,
    ChildrenChanged,
}

/// A replacement completion matters even if it names the same revision. An unrelated integration does not: revision numbers are the order of the single main line.
fn covers_children(items: &[ItemFact], origin: FlowOriginFact) -> bool {
    items.iter().all(|item| match item {
        ItemFact::Step { .. } => true,
        ItemFact::Linked {
            completion: Some(child),
            ..
        } => {
            origin.completion.is_some_and(|last| child.order <= last)
                && child
                    .revision
                    .is_none_or(|revision| revision <= origin.revision)
        }
        ItemFact::Linked {
            completion: None, ..
        } => false,
    })
}

/// Check after [`ready_for_flow_test`]. A report cannot displace a verdict from a test that started later, even if both tested the same work.
pub fn stale_flow_origin(
    facts: &ContainerFacts,
    origin: FlowOriginFact,
) -> Option<StaleFlowOrigin> {
    if facts
        .newest_flow_test
        .and_then(|test| test.origin)
        .is_some_and(|latest| latest.order > origin.order)
    {
        return Some(StaleFlowOrigin::NewerTest);
    }
    (!covers_children(&facts.items, origin)).then_some(StaleFlowOrigin::ChildrenChanged)
}

/// The state of a feature parent's flow test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowTestState {
    /// Every child is Done, but the newest verdict is absent or does not cover the finished work.
    Ready,
    Failed,
    Passed,
}

/// A feature with no linked child or an unfinished child takes no test. Recheck the latest verdict against every current completion, including when a fix has made a previous failure obsolete.
pub fn flow_test_state(facts: &ContainerFacts) -> Option<FlowTestState> {
    if !facts.feature || !children_done(&facts.items) {
        return None;
    }
    let newest = facts.newest_flow_test.filter(|test| {
        test.origin
            .is_some_and(|origin| covers_children(&facts.items, origin))
    });
    Some(match newest {
        None => FlowTestState::Ready,
        Some(test) if test.passed => FlowTestState::Passed,
        Some(_) => FlowTestState::Failed,
    })
}

/// True when the task has at least one linked item, every linked child is Done, every plain step is ticked, it never had a workspace, it is no human task, and it is neither completed nor archived. A parent that keeps an unticked plain step for its own work therefore completes through its own proposal instead. A feature parent also needs its flow test state to be `Passed`: a failed or missing test, or a pass from before a child's newest completion, keeps it open.
pub fn completes_by_children(facts: &ContainerFacts) -> bool {
    children_finished(facts)
        && (!facts.feature || flow_test_state(facts) == Some(FlowTestState::Passed))
}

/// True when a feature parent would complete by its children but has no valid pass: its flow test state is `Ready` or `Failed`, and it waits for the main agent's flow test.
pub fn awaits_flow_test(facts: &ContainerFacts) -> bool {
    children_finished(facts)
        && matches!(
            flow_test_state(facts),
            Some(FlowTestState::Ready | FlowTestState::Failed)
        )
}

/// Whether a flow test may be recorded on the task: it is a feature parent, and it has at least one linked child and every linked child is Done. A flow test checks the whole flow of a finished feature, so a test of a task with an open child would say nothing of the work still to come.
pub fn ready_for_flow_test(facts: &ContainerFacts) -> Result<(), FoldError> {
    if !facts.feature {
        return Err(FoldError::new(
            codes::TASK_NOT_FEATURE_PARENT,
            "the task is not a feature parent, so it takes no flow test",
        )
        .with_hint(
            "call get_task on the task's parent and record the flow test on the feature parent",
        ));
    }
    if !children_done(&facts.items) {
        return Err(FoldError::new(
            codes::FEATURE_CHILDREN_NOT_DONE,
            "the feature parent has a child that is not Done, or no linked child",
        )
        .with_hint("wait until every child is Done; fold tells the main agent when the feature is ready to test"));
    }
    Ok(())
}
