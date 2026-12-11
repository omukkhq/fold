use crate::error::{FoldError, codes};
use crate::time::Timestamp;

/// One checklist item as the container rule sees it. A linked item counts by its child's state, not by its tick: recompute ticks it in the same pass, and Done is final, so the two never disagree once the pass is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemFact {
    Step { ticked: bool },
    Linked { child_done: bool },
}

/// The newest flow test of a feature parent: whether it passed and when it was recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowTestFact {
    pub passed: bool,
    pub at: Timestamp,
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
    /// The newest completion of any linked child, `None` when no linked child has one.
    pub newest_child_completion: Option<Timestamp>,
    /// The newest flow test of the task, `None` when it has none.
    pub newest_flow_test: Option<FlowTestFact>,
}

/// At least one linked item, and every linked child is Done.
fn children_done(items: &[ItemFact]) -> bool {
    let mut linked = false;
    for item in items {
        match *item {
            ItemFact::Linked { child_done: false } => return false,
            ItemFact::Linked { child_done: true } => linked = true,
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

/// The newest flow test passed and was recorded strictly later than the newest child completion. A test in the same millisecond as that completion does not count, because the order of the two is unknown: it may have tested a main without the child's work.
fn flow_test_passed(facts: &ContainerFacts) -> bool {
    facts.newest_flow_test.is_some_and(|test| {
        test.passed
            && facts
                .newest_child_completion
                .is_none_or(|completed| test.at > completed)
    })
}

/// True when the task has at least one linked item, every linked child is Done, every plain step is ticked, it never had a workspace, it is no human task, and it is neither completed nor archived. A parent that keeps an unticked plain step for its own work therefore completes through its own proposal instead. A feature parent also needs its newest flow test to have passed strictly later than the newest child completion: a failed or missing test, or a pass from before a child's newest completion, keeps it open.
pub fn completes_by_children(facts: &ContainerFacts) -> bool {
    children_finished(facts) && (!facts.feature || flow_test_passed(facts))
}

/// True when a feature parent would complete by its children but has no valid pass: it waits for the main agent's flow test.
pub fn awaits_flow_test(facts: &ContainerFacts) -> bool {
    children_finished(facts) && facts.feature && !flow_test_passed(facts)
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
