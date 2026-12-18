use std::collections::BTreeMap;

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

use super::delegation::Delegation;
use super::plan_keys::is_key_byte;
use crate::{FoldError, codes};

/// Serde also accepts positional arrays for structs. Goal commands require named fields so that
/// a change of field order cannot change the meaning of a saved request.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(Fields(std::marker::PhantomData))
    }
}

fn optional_object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Ok(Option::<Object<T>>::deserialize(d)?.map(|object| object.0))
}

fn objects<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    let objects = Vec::<Object<T>>::deserialize(d)?;
    Ok(objects.into_iter().map(|object| object.0).collect())
}

/// The contents of one version, before the project assigns public numbers. A draft can have no criteria or milestones yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalDraft {
    pub outcome: String,
    pub rationale: String,
    pub constraints: Vec<String>,
    pub exclusions: Vec<String>,
    #[serde(deserialize_with = "objects")]
    pub criteria: Vec<CriterionDraft>,
    #[serde(deserialize_with = "objects")]
    pub milestones: Vec<MilestoneDraft>,
    /// The bounded planning this version proposes; without it the version is planned plan by plan. A draft without terms reads back with `None` and serializes without the key, so its replays compare equal.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_object"
    )]
    pub delegation: Option<Delegation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionDraft {
    pub key: String,
    pub required: bool,
    pub proof: ProofKind,
    pub expect: String,
    pub target: String,
}

super::define_names!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", try_from = "String")]
    pub enum ProofKind {
        Check = "check",
        Flow = "flow",
        Human = "human",
    }
);

impl TryFrom<String> for ProofKind {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or("proof must be check, flow or human")
    }
}

super::define_names!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", try_from = "String")]
    pub enum GoalDecision {
        Approve = "approve",
        Return = "return",
    }
);

impl TryFrom<String> for GoalDecision {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or("action must be approve or return")
    }
}

impl GoalDecision {
    pub fn check_reason(self, reason: Option<&str>) -> Result<(), FoldError> {
        if reason.is_some_and(|text| text.trim().is_empty() || text.contains('\0'))
            || (self == Self::Return && reason.is_none())
        {
            return Err(FoldError::new(codes::INVALID_REQUEST, "invalid goal decision reason")
                .with_detail("field", json!("reason"))
                .with_hint("explain what needs to change when returning a goal; omit the reason only for approval"));
        }
        Ok(())
    }
}

/// A person's decision on a submitted version. A version that proposes delegation terms takes an explicit choice about them, so a plain approval is never read as a grant and a grant is never given by accident. Only the approval or return is stored as the decision; a grant is its own record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalDecisionAction {
    Approve,
    /// Approves the version and grants the terms named by `digest`.
    ApproveWithDelegation {
        digest: String,
    },
    /// Approves the version and leaves its terms ungranted: the goal is planned plan by plan.
    ApproveWithoutDelegation,
    Return,
}

impl From<GoalDecision> for GoalDecisionAction {
    fn from(decision: GoalDecision) -> Self {
        match decision {
            GoalDecision::Approve => Self::Approve,
            GoalDecision::Return => Self::Return,
        }
    }
}

impl GoalDecisionAction {
    pub fn decision(&self) -> GoalDecision {
        match self {
            Self::Return => GoalDecision::Return,
            Self::Approve | Self::ApproveWithDelegation { .. } | Self::ApproveWithoutDelegation => {
                GoalDecision::Approve
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::ApproveWithDelegation { .. } => "approve_with_delegation",
            Self::ApproveWithoutDelegation => "approve_without_delegation",
            Self::Return => "return",
        }
    }

    /// Checks the choice against the digest of the version's terms, `None` when the version proposes none. A digest that names other terms means the person saw another version of them.
    pub fn check_choice(&self, terms: Option<&str>) -> Result<(), FoldError> {
        match (self, terms) {
            (Self::Approve, Some(_)) => Err(FoldError::new(
                codes::INVALID_REQUEST,
                "this goal version proposes a delegation, so the approval must say whether it grants it",
            )
            .with_detail("reason", json!("delegation_choice_required"))
            .with_hint("choose Approve goal and delegation or Approve goal, plan by plan; in the CLI, add --with-delegation with the digest fld goal show prints, or --without-delegation")),
            (Self::ApproveWithDelegation { .. }, None) => Err(FoldError::new(
                codes::INVALID_REQUEST,
                "this goal version proposes no delegation",
            )
            .with_detail("reason", json!("no_delegation"))
            .with_hint("approve the goal plan by plan")),
            (Self::ApproveWithDelegation { digest }, Some(terms)) if digest != terms => {
                Err(FoldError::new(
                    codes::GOAL_VERSION_STALE,
                    "the delegation digest does not name the terms of this version",
                )
                .with_detail("reason", json!("delegation_changed"))
                .with_hint(
                    "read the version again and compare its delegation terms before granting them",
                ))
            }
            _ => Ok(()),
        }
    }
}

/// Both lists refer to keys in this version. The order of milestones implies no dependencies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MilestoneDraft {
    pub key: String,
    pub outcome: String,
    pub criteria: Vec<String>,
    pub needs: Vec<String>,
}

/// The request key identifies a retry, so reject surrounding whitespace rather than silently changing the key.
pub fn check_request_key(key: &str) -> Result<(), FoldError> {
    if key.is_empty()
        || key.trim() != key
        || key.chars().nth(128).is_some()
        || key.contains(char::is_control)
    {
        return Err(invalid(
            "request_key",
            "invalid_key",
            "use 1 to 128 characters without control characters or leading or trailing whitespace for request_key",
        ));
    }
    Ok(())
}

/// Validation also finds the prerequisite order without changing the order in the outline.
#[derive(Debug)]
pub struct CheckedDraft<'a> {
    draft: &'a GoalDraft,
    ordered: Vec<&'a MilestoneDraft>,
}

impl<'a> CheckedDraft<'a> {
    pub fn draft(&self) -> &'a GoalDraft {
        self.draft
    }

    pub fn prerequisites_first(&self) -> impl Iterator<Item = &'a MilestoneDraft> + '_ {
        self.ordered.iter().copied()
    }

    pub fn dependents_first(&self) -> impl Iterator<Item = &'a MilestoneDraft> + '_ {
        self.ordered.iter().rev().copied()
    }
}

impl GoalDraft {
    /// The saved draft already has valid links. Required criteria can apply to the whole goal
    /// or to several milestones, so submission does not require one link per criterion.
    pub fn check_submission(&self) -> Result<(), FoldError> {
        if !self.criteria.iter().any(|criterion| criterion.required) {
            return Err(invalid(
                "criteria",
                "missing_required",
                "save a draft with at least one required criterion before submitting it",
            ));
        }
        if self.milestones.is_empty() {
            return Err(invalid(
                "milestones",
                "empty",
                "save a draft with at least one milestone before submitting it",
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<CheckedDraft<'_>, FoldError> {
        if self.outcome.trim().is_empty() {
            return Err(invalid(
                "outcome",
                "blank",
                "describe the outcome of the goal",
            ));
        }
        let criteria = index_keys("criteria.key", self.criteria.iter().map(|c| c.key.as_str()))?;
        for (index, criterion) in self.criteria.iter().enumerate() {
            if criterion.expect.trim().is_empty() {
                return Err(invalid(
                    "criteria.expect",
                    "blank",
                    "describe what the criterion must demonstrate",
                )
                .with_detail("position", json!(index + 1)));
            }
        }
        let milestones = index_keys(
            "milestones.key",
            self.milestones.iter().map(|m| m.key.as_str()),
        )?;
        for (index, milestone) in self.milestones.iter().enumerate() {
            if milestone.outcome.trim().is_empty() {
                return Err(invalid(
                    "milestones.outcome",
                    "blank",
                    "describe the outcome of the milestone",
                )
                .with_detail("position", json!(index + 1)));
            }
        }
        if let Some(delegation) = &self.delegation {
            delegation.check_terms()?;
        }
        self.check_links("milestones.criteria", &criteria, |m| &m.criteria)?;
        self.check_links("milestones.needs", &milestones, |m| &m.needs)?;
        self.check_cycles(&milestones)
    }

    fn check_links(
        &self,
        field: &'static str,
        keys: &BTreeMap<&str, usize>,
        links: impl Fn(&MilestoneDraft) -> &[String],
    ) -> Result<(), FoldError> {
        // A criterion or prerequisite can appear in many milestones but only once in each.
        let mut last_position = vec![0; keys.len()];
        for (index, milestone) in self.milestones.iter().enumerate() {
            let position = index + 1;
            for (item, key) in links(milestone).iter().enumerate() {
                let error = |reason, hint| {
                    invalid(field, reason, hint)
                        .with_detail("position", json!(position))
                        .with_detail("item", json!(item + 1))
                };
                let Some(&target) = keys.get(key.as_str()) else {
                    return Err(error(
                        "unknown_key",
                        "use a criterion key from this draft in criteria and a milestone key from this draft in needs",
                    ));
                };
                if last_position[target] == position {
                    return Err(error(
                        "duplicate_link",
                        "list each key only once in the milestone's list",
                    ));
                }
                last_position[target] = position;
            }
        }
        Ok(())
    }

    /// Follow the checked links iteratively so that the depth of a draft cannot exhaust the call stack.
    fn check_cycles(&self, keys: &BTreeMap<&str, usize>) -> Result<CheckedDraft<'_>, FoldError> {
        #[derive(Clone, Copy)]
        enum Visit {
            Unseen,
            OnPath,
            Done,
        }
        let mut visits = vec![Visit::Unseen; self.milestones.len()];
        let mut ordered = Vec::with_capacity(self.milestones.len());
        let mut path = Vec::new();
        for (root, milestone) in self.milestones.iter().enumerate() {
            if matches!(visits[root], Visit::Done) {
                continue;
            }
            visits[root] = Visit::OnPath;
            path.push((root, milestone.needs.iter().enumerate()));
            while let Some((source, needs)) = path.last_mut() {
                let Some((item, key)) = needs.next() else {
                    visits[*source] = Visit::Done;
                    ordered.push(&self.milestones[*source]);
                    path.pop();
                    continue;
                };
                let target = keys[key.as_str()];
                match visits[target] {
                    Visit::Done => {}
                    Visit::OnPath => {
                        return Err(invalid(
                            "milestones.needs",
                            "cycle",
                            "remove the prerequisite that makes this milestone depend on itself, directly or indirectly",
                        )
                        .with_detail("position", json!(*source + 1))
                        .with_detail("item", json!(item + 1)));
                    }
                    Visit::Unseen => {
                        visits[target] = Visit::OnPath;
                        path.push((target, self.milestones[target].needs.iter().enumerate()));
                    }
                }
            }
        }
        Ok(CheckedDraft {
            draft: self,
            ordered,
        })
    }
}

fn index_keys<'a>(
    field: &'static str,
    keys: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<&'a str, usize>, FoldError> {
    let mut positions = BTreeMap::new();
    for (index, key) in keys.enumerate() {
        if key.len() > 64
            || !key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            || !key.bytes().all(is_key_byte)
        {
            return Err(invalid(field, "invalid_key", "start each key with an ASCII letter and use up to 64 ASCII letters, digits, - or _ in total")
                .with_detail("position", json!(index + 1)));
        }
        if positions.insert(key, index).is_some() {
            return Err(invalid(
                field,
                "duplicate_key",
                "give each criterion its own key and each milestone its own key",
            )
            .with_detail("position", json!(index + 1)));
        }
    }
    Ok(positions)
}

fn invalid(field: &'static str, reason: &'static str, hint: &'static str) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("invalid goal draft field: {field}"),
    )
    .with_details([("field", json!(field)), ("reason", json!(reason))])
    .with_hint(hint)
}
