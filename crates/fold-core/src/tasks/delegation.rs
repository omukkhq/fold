use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

use super::TaskKind;
use super::goals::Object;
use crate::{AreaName, FoldError, GoalId, Timestamp, codes};

/// The longest model name a delegation lists, in bytes, as a worker route stores it.
pub const MAX_MODEL_BYTES: usize = 128;

/// The longest name of an external resource a delegation or a change lists, in bytes.
pub const MAX_RESOURCE_BYTES: usize = 128;

/// The largest spending amount a delegation or a change names: one billion dollars in micro-dollars, which SQLite holds exactly.
pub const MAX_SPEND_MICRO_USD: u64 = 1_000_000_000_000_000;

/// How a digest names its terms. A stored digest keeps the encoding it was written with, so a grant of an older version still names exactly the terms its person read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestEncoding {
    /// The terms without providers, payers, spending ceiling and external resources.
    V1 = 1,
    V2 = 2,
}

impl DigestEncoding {
    /// The encoding of every new goal version.
    pub const CURRENT: Self = Self::V2;
}

super::define_names!(
    /// A change main may make under a delegation without a person's decision on the exact plan.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", try_from = "String")]
    pub enum DelegatedOp {
        Publish = "publish",
        Split = "split",
        Order = "order",
        AddPrerequisite = "add_prerequisite",
        Retry = "retry",
    }
);

impl TryFrom<String> for DelegatedOp {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
            .ok_or("operation must be publish, split, order, add_prerequisite or retry")
    }
}

/// The bounds of one delegation. Each is checked against the project's own limits, so a grant can never allow a plan the plan commands would refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_tasks_per_revision: u32,
    pub max_revisions: u32,
    pub max_retries: u32,
}

impl Limits {
    pub const TASKS: std::ops::RangeInclusive<u32> = 1..=100;
    pub const REVISIONS: std::ops::RangeInclusive<u32> = 1..=1000;
    pub const RETRIES: std::ops::RangeInclusive<u32> = 0..=20;
}

/// The terms a goal version proposes for bounded planning. Areas, kinds and models stay text as the author wrote them, as the rest of a draft does, and [`Delegation::check_terms`] checks them; the sets are sorted, so two drafts with the same terms compare equal and have one digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub operations: BTreeSet<DelegatedOp>,
    pub areas: BTreeSet<String>,
    pub kinds: BTreeSet<String>,
    /// The models a delegated task may name. An empty set permits no model override.
    #[serde(default)]
    pub models: BTreeSet<String>,
    /// Each delegated task in one of these areas must carry a human review mark.
    #[serde(default)]
    pub human_review_areas: BTreeSet<String>,
    #[serde(default)]
    pub allow_main_approves: bool,
    #[serde(deserialize_with = "object")]
    pub limits: Limits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// The providers whose models a delegated change may name, as omp names them. A change that names any other provider goes to a person.
    #[serde(default)]
    pub providers: BTreeSet<String>,
    /// The accounts a delegated change may name as payer. A change that names any other payer goes to a person.
    #[serde(default)]
    pub payers: BTreeSet<String>,
    /// The most spending, in micro-dollars, that the delegated changes of this goal version may declare together. Without a ceiling, a change that declares any spending goes to a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spend_micro_usd: Option<u64>,
    /// The external resources, such as a hosted service, a delegated change may name. A change that names any other goes to a person.
    #[serde(default)]
    pub external_resources: BTreeSet<String>,
}

fn object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    Object::<T>::deserialize(d).map(|object| object.0)
}

impl Delegation {
    /// The rules that hold without the project: at least one operation, known kinds, area names and models in their form, review areas among the delegated areas and limits in range.
    pub fn check_terms(&self) -> Result<(), FoldError> {
        if self.operations.is_empty() {
            return Err(invalid(
                "delegation.operations",
                "empty",
                "list at least one of publish, split, order, add_prerequisite or retry",
            ));
        }
        for area in self.areas.iter().chain(&self.human_review_areas) {
            if AreaName::parse(area).is_err() {
                return Err(invalid(
                    "delegation.areas",
                    "invalid_area",
                    "name each area as the project's area list does",
                )
                .with_detail("area", json!(area)));
            }
        }
        if let Some(area) = self
            .human_review_areas
            .iter()
            .find(|area| !self.areas.contains(*area))
        {
            return Err(invalid(
                "delegation.human_review_areas",
                "area_not_delegated",
                "list a review area also in areas, or take it off human_review_areas",
            )
            .with_detail("area", json!(area)));
        }
        if let Some(kind) = self
            .kinds
            .iter()
            .find(|kind| TaskKind::parse(kind).is_none())
        {
            return Err(invalid(
                "delegation.kinds",
                "invalid_kind",
                "use proposal, no_proposal or human for each kind",
            )
            .with_detail("kind", json!(kind)));
        }
        if self.models.iter().any(|model| {
            model.trim().is_empty() || model.len() > MAX_MODEL_BYTES || model.contains('\0')
        }) {
            return Err(invalid(
                "delegation.models",
                "invalid_model",
                "name each model with 1 to 128 bytes of text",
            ));
        }
        if let Some(provider) = self
            .providers
            .iter()
            .find(|p| !crate::config::is_provider(p))
        {
            return Err(invalid(
                "delegation.providers",
                "invalid_provider",
                "name each provider as omp does, such as openai-codex",
            )
            .with_detail("provider", json!(provider)));
        }
        // A listed model whose provider the terms leave out would escalate every task that names it, so the person lists both or neither.
        if let Some(model) = self.models.iter().find(|model| {
            crate::config::omp_provider(model).is_some_and(|p| !self.providers.contains(p))
        }) {
            return Err(invalid(
                "delegation.models",
                "provider_not_listed",
                "add the provider of each omp model, the part before the slash, to providers, or take the model off models",
            )
            .with_detail("model", json!(model)));
        }
        if let Some(payer) = self.payers.iter().find(|p| !is_payer(p)) {
            return Err(invalid(
                "delegation.payers",
                "invalid_payer",
                "name each payer by its fold account name, such as work",
            )
            .with_detail("payer", json!(payer)));
        }
        if self.external_resources.iter().any(|r| !is_resource(r)) {
            return Err(invalid(
                "delegation.external_resources",
                "invalid_resource",
                "name each external resource with 1 to 128 bytes of text",
            ));
        }
        if self
            .max_spend_micro_usd
            .is_some_and(|spend| !is_spend(spend))
        {
            return Err(invalid(
                "delegation.max_spend_micro_usd",
                "out_of_range",
                "give a spending ceiling of 1 to 10^15 micro-dollars, or leave it out",
            ));
        }
        let limits = &self.limits;
        for (field, value, range) in [
            (
                "delegation.limits.max_tasks_per_revision",
                limits.max_tasks_per_revision,
                Limits::TASKS,
            ),
            (
                "delegation.limits.max_revisions",
                limits.max_revisions,
                Limits::REVISIONS,
            ),
            (
                "delegation.limits.max_retries",
                limits.max_retries,
                Limits::RETRIES,
            ),
        ] {
            if !range.contains(&value) {
                return Err(invalid(
                    field,
                    "out_of_range",
                    "keep max_tasks_per_revision 1 to 100, max_revisions 1 to 1000 and max_retries 0 to 20",
                )
                .with_details([
                    ("field", json!(field)),
                    ("reason", json!("out_of_range")),
                    ("min", json!(range.start())),
                    ("max", json!(range.end())),
                ]));
            }
        }
        Ok(())
    }

    /// The rules that need the project: every area exists, and the terms have not already expired at `now`.
    pub fn validate(&self, areas: &[AreaName], now: Timestamp) -> Result<(), FoldError> {
        self.check_terms()?;
        if let Some(area) = self
            .areas
            .iter()
            .find(|area| !areas.iter().any(|known| known.as_str() == area.as_str()))
        {
            return Err(invalid(
                "delegation.areas",
                "unknown_area",
                "name an area the project defines; call list_areas to see them",
            )
            .with_detail("area", json!(area)));
        }
        if self.expires_at.is_some_and(|at| at <= now) {
            return Err(invalid(
                "delegation.expires_at",
                "in_the_past",
                "choose an expiry after now, or omit expires_at",
            ));
        }
        Ok(())
    }

    pub fn permits(&self, op: DelegatedOp) -> bool {
        self.operations.contains(&op)
    }

    /// Names the exact terms of a new goal version, in [`DigestEncoding::CURRENT`].
    pub fn digest(&self, goal: GoalId, version: u32) -> String {
        self.digest_in(goal, version, DigestEncoding::CURRENT)
    }

    /// Names the exact terms of one goal version. Every field is written with its length or count first, in one fixed order, so no two sets of terms share an encoding and a change to the serde form cannot change a digest. V1 has no field for the boundaries that V2 adds, so only terms without them have a V1 digest that names them.
    pub fn digest_in(&self, goal: GoalId, version: u32, encoding: DigestEncoding) -> String {
        let mut hash = blake3::Hasher::new_derive_key(match encoding {
            DigestEncoding::V1 => "fold goal delegation v1",
            DigestEncoding::V2 => "fold goal delegation v2",
        });
        hash.update(&goal.number().to_le_bytes());
        hash.update(&version.to_le_bytes());
        let strings = |hash: &mut blake3::Hasher, items: &mut dyn Iterator<Item = &str>| {
            let items: Vec<&str> = items.collect();
            hash.update(&(items.len() as u64).to_le_bytes());
            for item in items {
                hash.update(&(item.len() as u64).to_le_bytes());
                hash.update(item.as_bytes());
            }
        };
        strings(&mut hash, &mut self.operations.iter().map(|op| op.as_str()));
        strings(&mut hash, &mut self.areas.iter().map(String::as_str));
        strings(&mut hash, &mut self.kinds.iter().map(String::as_str));
        strings(&mut hash, &mut self.models.iter().map(String::as_str));
        strings(
            &mut hash,
            &mut self.human_review_areas.iter().map(String::as_str),
        );
        hash.update(&[u8::from(self.allow_main_approves)]);
        hash.update(&self.limits.max_tasks_per_revision.to_le_bytes());
        hash.update(&self.limits.max_revisions.to_le_bytes());
        hash.update(&self.limits.max_retries.to_le_bytes());
        match self.expires_at {
            None => hash.update(&[0]),
            Some(at) => hash.update(&[1]).update(&at.as_millis().to_le_bytes()),
        };
        if encoding == DigestEncoding::V2 {
            strings(&mut hash, &mut self.providers.iter().map(String::as_str));
            strings(&mut hash, &mut self.payers.iter().map(String::as_str));
            match self.max_spend_micro_usd {
                None => hash.update(&[0]),
                Some(spend) => hash.update(&[1]).update(&spend.to_le_bytes()),
            };
            strings(
                &mut hash,
                &mut self.external_resources.iter().map(String::as_str),
            );
        }
        hash.finalize().to_hex().to_string()
    }

    /// Whether the terms use any boundary that only [`DigestEncoding::V2`] names.
    pub fn has_boundaries(&self) -> bool {
        !self.providers.is_empty()
            || !self.payers.is_empty()
            || self.max_spend_micro_usd.is_some()
            || !self.external_resources.is_empty()
    }
}

/// A payer is a fold account, named in its canonical form.
pub fn is_payer(text: &str) -> bool {
    crate::agents::accounts::AccountName::parse(text).is_ok_and(|name| name.as_str() == text)
}

pub fn is_resource(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_RESOURCE_BYTES
        && !text.chars().any(char::is_control)
}

pub fn is_spend(micro_usd: u64) -> bool {
    (1..=MAX_SPEND_MICRO_USD).contains(&micro_usd)
}

super::define_names!(
    /// Where the delegation of one goal version stands.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DelegationStanding {
        /// The version proposes no delegation: plan by plan.
        None = "none",
        /// The terms wait for a person's grant.
        Proposed = "proposed",
        Granted = "granted",
        Revoked = "revoked",
        Expired = "expired",
        /// A newer version of the goal is approved, which ends the delegation of this one.
        Superseded = "superseded",
    }
);

/// `active` is the goal's highest approved version. A delegation ends on revocation, on expiry, or when a newer version is approved; the first of these that holds names the standing.
pub fn standing(
    has_terms: bool,
    granted: bool,
    revoked: bool,
    expires_at: Option<Timestamp>,
    version: u32,
    active: Option<u32>,
    now: Timestamp,
) -> DelegationStanding {
    if !has_terms {
        DelegationStanding::None
    } else if active.is_some_and(|active| active > version) {
        DelegationStanding::Superseded
    } else if revoked {
        DelegationStanding::Revoked
    } else if expires_at.is_some_and(|at| at <= now) {
        DelegationStanding::Expired
    } else if granted && active == Some(version) {
        DelegationStanding::Granted
    } else {
        DelegationStanding::Proposed
    }
}

fn invalid(field: &'static str, reason: &'static str, hint: &'static str) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("invalid goal draft field: {field}"),
    )
    .with_details([("field", json!(field)), ("reason", json!(reason))])
    .with_hint(hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn terms() -> Delegation {
        Delegation {
            operations: [DelegatedOp::Publish, DelegatedOp::Split]
                .into_iter()
                .collect(),
            areas: ["backend".to_owned(), "frontend".to_owned()]
                .into_iter()
                .collect(),
            kinds: ["proposal".to_owned()].into_iter().collect(),
            models: BTreeSet::new(),
            human_review_areas: ["frontend".to_owned()].into_iter().collect(),
            allow_main_approves: false,
            limits: Limits {
                max_tasks_per_revision: 8,
                max_revisions: 4,
                max_retries: 2,
            },
            expires_at: None,
            providers: BTreeSet::new(),
            payers: BTreeSet::new(),
            max_spend_micro_usd: None,
            external_resources: BTreeSet::new(),
        }
    }

    fn bounded() -> Delegation {
        Delegation {
            providers: ["openai-codex".to_owned()].into_iter().collect(),
            payers: ["work".to_owned()].into_iter().collect(),
            max_spend_micro_usd: Some(5_000_000),
            external_resources: ["hosted queue".to_owned()].into_iter().collect(),
            ..terms()
        }
    }

    fn goal(number: u32) -> GoalId {
        GoalId::from_number(number).unwrap()
    }

    #[test]
    fn the_digest_is_pinned_for_fixed_terms() {
        assert_eq!(
            terms().digest_in(goal(7), 1, DigestEncoding::V1),
            "fb7fa75db9cb1e739dde2901f55c6c80bc52599352d08fa99f99ace7c543b669",
            "a change of the first encoding changes every digest granted before the boundaries"
        );
        assert_eq!(
            bounded().digest(goal(7), 1),
            "b822a32c334349a7ee5770bfee28bf6896dc266cc4837131284937a97908a1c6",
            "a change of the encoding changes every granted digest"
        );
    }

    #[test]
    fn the_second_encoding_names_each_boundary() {
        let base = bounded();
        let digest = base.digest(goal(7), 1);
        assert_ne!(digest, base.digest_in(goal(7), 1, DigestEncoding::V1));
        assert_ne!(
            terms().digest(goal(7), 1),
            terms().digest_in(goal(7), 1, DigestEncoding::V1)
        );
        for change in [
            |d: &mut Delegation| d.providers.clear(),
            |d: &mut Delegation| d.payers.clear(),
            |d: &mut Delegation| d.max_spend_micro_usd = Some(5_000_001),
            |d: &mut Delegation| d.max_spend_micro_usd = None,
            |d: &mut Delegation| d.external_resources.clear(),
        ] {
            let mut changed = base.clone();
            change(&mut changed);
            assert_ne!(digest, changed.digest(goal(7), 1));
        }
        // A provider moved into the payers must not keep the encoding.
        let mut moved = base.clone();
        moved.providers.clear();
        moved.payers.insert("openai-codex".to_owned());
        assert_ne!(digest, moved.digest(goal(7), 1));
        assert!(base.has_boundaries());
        assert!(!terms().has_boundaries());
    }

    #[test]
    fn the_digest_names_the_goal_version_and_each_term() {
        let base = terms();
        let digest = base.digest(goal(7), 1);
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(digest, base.digest(goal(7), 2));
        assert_ne!(digest, base.digest(goal(8), 1));
        let mut changed = base.clone();
        changed.allow_main_approves = true;
        assert_ne!(digest, changed.digest(goal(7), 1));
        let mut changed = base.clone();
        changed.expires_at = Some(ts(0));
        assert_ne!(digest, changed.digest(goal(7), 1));
        let mut changed = base.clone();
        changed.limits.max_retries = 3;
        assert_ne!(digest, changed.digest(goal(7), 1));
        // One area moved from one set to the next must not keep the encoding.
        let mut moved = base.clone();
        moved.human_review_areas.clear();
        moved.models.insert("frontend".to_owned());
        assert_ne!(digest, moved.digest(goal(7), 1));
    }

    #[test]
    fn a_saved_delegation_reads_back_equal_and_refuses_unknown_fields() {
        let text = serde_json::to_string(&terms()).unwrap();
        let back: Delegation = serde_json::from_str(&text).unwrap();
        assert_eq!(back, terms());
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["planning"] = json!("bounded");
        assert!(serde_json::from_value::<Delegation>(value).is_err());
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["limits"] = json!([8, 4, 2]);
        assert!(serde_json::from_value::<Delegation>(value).is_err());
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["operations"] = json!(["publish", "rewrite"]);
        assert!(serde_json::from_value::<Delegation>(value).is_err());
    }

    #[test]
    fn check_terms_refuses_each_broken_rule() {
        assert_eq!(terms().check_terms(), Ok(()));
        let reason = |d: Delegation| {
            d.check_terms().unwrap_err().details().unwrap()["reason"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let mut d = terms();
        d.operations.clear();
        assert_eq!(reason(d), "empty");
        let mut d = terms();
        d.areas.insert("Front End".to_owned());
        assert_eq!(reason(d), "invalid_area");
        let mut d = terms();
        d.human_review_areas.insert("docs".to_owned());
        assert_eq!(reason(d), "area_not_delegated");
        let mut d = terms();
        d.kinds.insert("design".to_owned());
        assert_eq!(reason(d), "invalid_kind");
        let mut d = terms();
        d.models.insert(" ".to_owned());
        assert_eq!(reason(d), "invalid_model");
        let mut d = terms();
        d.models.insert("m".repeat(MAX_MODEL_BYTES + 1));
        assert_eq!(reason(d), "invalid_model");
        assert_eq!(bounded().check_terms(), Ok(()));
        let mut d = bounded();
        d.providers.insert("Open AI".to_owned());
        assert_eq!(reason(d), "invalid_provider");
        let mut d = bounded();
        d.models.insert("openai-codex/gpt-5.5".to_owned());
        assert_eq!(d.check_terms(), Ok(()), "its provider is listed");
        d.models.insert("together/kimi-k2".to_owned());
        let error = d.check_terms().unwrap_err();
        assert_eq!(error.details().unwrap()["reason"], "provider_not_listed");
        assert_eq!(error.details().unwrap()["model"], "together/kimi-k2");
        let mut d = bounded();
        d.payers.insert("Work Account".to_owned());
        assert_eq!(reason(d), "invalid_payer");
        let mut d = bounded();
        d.external_resources.insert("bucket\n".to_owned());
        assert_eq!(reason(d), "invalid_resource");
        let mut d = bounded();
        d.external_resources
            .insert("r".repeat(MAX_RESOURCE_BYTES + 1));
        assert_eq!(reason(d), "invalid_resource");
        for spend in [0, MAX_SPEND_MICRO_USD + 1] {
            let mut d = bounded();
            d.max_spend_micro_usd = Some(spend);
            assert_eq!(reason(d), "out_of_range");
        }
        for change in [
            |l: &mut Limits| l.max_tasks_per_revision = 0,
            |l: &mut Limits| l.max_tasks_per_revision = 101,
            |l: &mut Limits| l.max_revisions = 0,
            |l: &mut Limits| l.max_revisions = 1001,
            |l: &mut Limits| l.max_retries = 21,
        ] {
            let mut d = terms();
            change(&mut d.limits);
            assert_eq!(reason(d), "out_of_range");
        }
    }

    #[test]
    fn validate_needs_known_areas_and_a_future_expiry() {
        let known = [
            AreaName::parse("backend").unwrap(),
            AreaName::parse("frontend").unwrap(),
        ];
        assert_eq!(terms().validate(&known, ts(100)), Ok(()));
        let error = terms().validate(&known[..1], ts(100)).unwrap_err();
        assert_eq!(error.details().unwrap()["reason"], "unknown_area");
        let mut d = terms();
        d.expires_at = Some(ts(100));
        let error = d.validate(&known, ts(100)).unwrap_err();
        assert_eq!(error.details().unwrap()["reason"], "in_the_past");
        d.expires_at = Some(ts(101));
        assert_eq!(d.validate(&known, ts(100)), Ok(()));
    }

    #[test]
    fn standing_ends_on_revocation_expiry_or_a_newer_approval() {
        use DelegationStanding as S;
        let now = ts(50);
        assert_eq!(standing(false, true, false, None, 1, Some(1), now), S::None);
        assert_eq!(
            standing(true, false, false, None, 1, None, now),
            S::Proposed
        );
        assert_eq!(
            standing(true, false, false, None, 1, Some(1), now),
            S::Proposed
        );
        assert_eq!(
            standing(true, true, false, None, 1, Some(1), now),
            S::Granted
        );
        assert_eq!(
            standing(true, true, true, None, 1, Some(1), now),
            S::Revoked
        );
        assert_eq!(
            standing(true, true, false, Some(ts(50)), 1, Some(1), now),
            S::Expired
        );
        assert_eq!(
            standing(true, true, false, Some(ts(51)), 1, Some(1), now),
            S::Granted
        );
        assert_eq!(
            standing(true, true, false, None, 1, Some(2), now),
            S::Superseded
        );
        assert_eq!(
            standing(true, true, true, None, 1, Some(2), now),
            S::Superseded
        );
        // A grant of an older version never makes a later draft granted.
        assert_eq!(
            standing(true, true, false, None, 2, Some(1), now),
            S::Proposed
        );
    }

    fn any_terms() -> impl Strategy<Value = Delegation> {
        let names = prop::collection::btree_set("[a-z][a-z0-9-]{0,6}", 0..4);
        (
            prop::collection::btree_set(prop::sample::select(DelegatedOp::ALL.to_vec()), 1..5),
            names.clone(),
            prop::collection::btree_set(
                prop::sample::select(vec!["proposal", "no_proposal", "human"]),
                0..3,
            ),
            names,
            any::<bool>(),
            (1u32..=100, 1u32..=1000, 0u32..=20),
            prop::option::of(0i64..1_000_000),
            (
                prop::collection::btree_set("[a-z][a-z0-9-]{0,6}", 0..3),
                prop::collection::btree_set("[a-z][a-z0-9_]{0,6}", 0..3),
                prop::option::of(1u64..=MAX_SPEND_MICRO_USD),
                prop::collection::btree_set("[a-z][a-z0-9 ]{0,8}", 0..3),
            ),
        )
            .prop_map(
                |(operations, areas, kinds, models, approves, limits, expires, bounds)| {
                    Delegation {
                        operations,
                        human_review_areas: areas.iter().take(1).cloned().collect(),
                        areas,
                        kinds: kinds.into_iter().map(str::to_owned).collect(),
                        models,
                        allow_main_approves: approves,
                        limits: Limits {
                            max_tasks_per_revision: limits.0,
                            max_revisions: limits.1,
                            max_retries: limits.2,
                        },
                        expires_at: expires.map(ts),
                        providers: bounds.0,
                        payers: bounds.1,
                        max_spend_micro_usd: bounds.2,
                        external_resources: bounds.3,
                    }
                },
            )
    }

    proptest! {
        #[test]
        fn the_digest_survives_a_serde_round_trip(d in any_terms(), version in 1u32..10) {
            prop_assert_eq!(d.check_terms(), Ok(()));
            let back: Delegation = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
            prop_assert_eq!(back.digest(goal(3), version), d.digest(goal(3), version));
        }

        #[test]
        fn two_terms_share_a_digest_only_when_equal(a in any_terms(), b in any_terms()) {
            prop_assert_eq!(a == b, a.digest(goal(3), 1) == b.digest(goal(3), 1));
        }
    }
}
