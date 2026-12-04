use fold_core::tasks::decisions::{DecisionLine, is_date, matches, parse_decisions};
use fold_core::{AreaName, FoldError, TaskId, TaskTitle, codes};
use serde_json::json;

use super::{TaskError, TaskService};
use crate::services::agents::named_area;

/// One item of a task's `Decisions` section.
#[derive(Debug, Clone)]
pub struct TaskDecision {
    pub task: TaskId,
    pub title: TaskTitle,
    pub line: DecisionLine,
}

/// Which decisions [`TaskService::decisions`] lists.
#[derive(Debug, Default)]
pub struct DecisionFilter {
    /// Words that each occur in a listed line; empty lists every line.
    pub query: String,
    pub area: Option<AreaName>,
    /// A `YYYY-MM-DD` date; an entry of an earlier date is left out.
    pub since: Option<String>,
}

impl TaskService {
    /// The items of every task's `Decisions` section, archived tasks too, in task number order and in section order within a task. An item without the entry form has no date, so `since` keeps it. An unknown area is `area_not_found`; a `since` that is not a real `YYYY-MM-DD` date is `invalid_request`.
    pub async fn decisions(&self, filter: &DecisionFilter) -> Result<Vec<TaskDecision>, TaskError> {
        if let Some(since) = &filter.since
            && !is_date(since)
        {
            return Err(TaskError::Fold(
                FoldError::new(codes::INVALID_REQUEST, "since is a date as YYYY-MM-DD")
                    .with_details([("field", json!("since"))])
                    .with_hint(
                        "call list_decisions with since such as 2026-12-04, or leave it out",
                    ),
            ));
        }
        let label = match &filter.area {
            Some(name) => Some(
                named_area::<TaskError>(self.store.read(), name)
                    .await?
                    .label,
            ),
            None => None,
        };
        let tasks = self.list(true).await?;
        Ok(tasks
            .into_iter()
            .filter(|task| {
                label
                    .as_ref()
                    .is_none_or(|label| task.labels.iter().any(|own| &own.name == label))
            })
            .flat_map(|task| {
                parse_decisions(task.description.as_str())
                    .into_iter()
                    .map(move |line| TaskDecision {
                        task: task.id,
                        title: task.title.clone(),
                        line,
                    })
            })
            .filter(|decision| {
                let recent = match (&decision.line, &filter.since) {
                    (DecisionLine::Entry(entry), Some(since)) => entry.date >= *since,
                    _ => true,
                };
                recent && matches(&decision.line, &filter.query)
            })
            .collect())
    }
}
