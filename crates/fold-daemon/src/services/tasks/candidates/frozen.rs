use std::collections::BTreeMap;

use fold_core::tasks::overlap::expected_paths;
use fold_core::tasks::{PlanRef, PlannedChecklistItem, PlannedReview, PlannedTask};
use fold_core::{AreaName, FoldError, HumanName, LabelName, TaskDescription, TaskTitle};
use fold_store::StoreError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct FrozenStep {
    pub text: String,
    #[schema(required = true)]
    pub checklist: Option<String>,
}

/// The exact command the human sees, including the area resolved from the task's labels.
#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct FrozenTask {
    pub key: String,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub labels: Vec<String>,
    pub needs: Vec<String>,
    #[schema(required = true)]
    pub parent: Option<String>,
    #[schema(required = true)]
    pub reviewer: Option<String>,
    #[schema(required = true)]
    pub review_reason: Option<String>,
    #[schema(required = true)]
    pub hold: Option<String>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub area: Option<String>,
    pub checklist: Vec<FrozenStep>,
    pub main_approves: bool,
    pub feature: bool,
    /// Left out when there are none, so a command without them reads as it was frozen before they existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub expected_paths: Vec<String>,
}

fn reference(value: &PlanRef) -> String {
    match value {
        PlanRef::Existing(id) => id.to_string(),
        PlanRef::Key(key) => key.clone(),
    }
}

pub(super) fn freeze(
    tasks: &[PlannedTask],
    models: &BTreeMap<String, String>,
    areas: &[(AreaName, LabelName)],
) -> Vec<FrozenTask> {
    tasks
        .iter()
        .map(|task| FrozenTask {
            key: task.key.clone(),
            title: task.title.as_str().to_owned(),
            description: task.description.as_str().to_owned(),
            kind: task.kind.as_str().to_owned(),
            labels: task.labels.iter().map(ToString::to_string).collect(),
            needs: task.needs.iter().map(reference).collect(),
            parent: task.parent.as_ref().map(reference),
            reviewer: task
                .human_review
                .as_ref()
                .and_then(|r| r.reviewer.as_ref())
                .map(ToString::to_string),
            review_reason: task.human_review.as_ref().map(|r| r.reason.clone()),
            hold: task.hold.clone(),
            model: models.get(&task.key).cloned(),
            area: areas
                .iter()
                .find(|(_, label)| task.labels.contains(label))
                .map(|(name, _)| name.to_string()),
            checklist: task
                .checklist
                .iter()
                .map(|step| FrozenStep {
                    text: step.text.clone(),
                    checklist: step.checklist.clone(),
                })
                .collect(),
            main_approves: task.main_approves,
            feature: task.feature,
            expected_paths: task
                .expected_paths
                .iter()
                .map(|path| path.as_str().to_owned())
                .collect(),
        })
        .collect()
}

pub(super) fn read(command: &str) -> Result<Vec<FrozenTask>, StoreError> {
    serde_json::from_str(command).map_err(|_| StoreError::Corrupt("plan_candidates.command"))
}

impl FrozenTask {
    pub(super) fn into_task(self) -> Result<PlannedTask, FoldError> {
        let human_review = if let Some(reason) = self.review_reason {
            Some(PlannedReview {
                reason,
                reviewer: self.reviewer.as_deref().map(HumanName::parse).transpose()?,
            })
        } else {
            None
        };
        Ok(PlannedTask {
            key: self.key,
            title: TaskTitle::parse(&self.title)?,
            description: TaskDescription::new(self.description),
            kind: self.kind.parse()?,
            labels: self
                .labels
                .iter()
                .map(|name| LabelName::parse(name))
                .collect::<Result<_, _>>()?,
            needs: self.needs.iter().map(|text| PlanRef::parse(text)).collect(),
            parent: self.parent.as_deref().map(PlanRef::parse),
            human_review,
            hold: self.hold,
            checklist: self
                .checklist
                .into_iter()
                .map(|step| PlannedChecklistItem {
                    text: step.text,
                    checklist: step.checklist,
                })
                .collect(),
            main_approves: self.main_approves,
            feature: self.feature,
            expected_paths: expected_paths(&self.expected_paths)?,
        })
    }
}
