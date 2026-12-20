use std::collections::BTreeMap;

use crate::accounts::AccountName;
use crate::config::Runtime;
use crate::{
    AgentName, AreaName, GoalId, MilestoneId, ProposalId, Role, TaskId, Timestamp, WorkerState,
};

/// What one turn of a session cost, and the session's running total after it. Claude Code reports the running total of the session in each result, and `--resume` goes on from the total the session had, so a turn costs what the total grew by. A total below `session_total` comes from a process that counted again from nothing, so all of it is the turn's; a total of 0 is a result without a count, such as an answer to an interrupt, and changes nothing.
pub fn session_turn(reported: u64, session_total: u64) -> (u64, u64) {
    if reported >= session_total {
        (reported - session_total, reported)
    } else if reported == 0 {
        (0, session_total)
    } else {
        (reported, reported)
    }
}

/// The slot of the cost by time for a range of at most [`SHORT_RANGE_MILLIS`]: every time zone's offset is a whole number of quarter hours, so the slots add up to the local hours and days of any viewer.
pub const SHORT_SLOT_MILLIS: i64 = 15 * 60 * 1000;

/// The slot of a longer range, which a viewer adds up into days only. A time zone with a half-hour offset sees each hour slot in the day it starts in.
pub const LONG_SLOT_MILLIS: i64 = 60 * 60 * 1000;

/// The longest range that gets [`SHORT_SLOT_MILLIS`]: seven days and the hour a clock change adds.
pub const SHORT_RANGE_MILLIS: i64 = (7 * 24 + 1) * 60 * 60 * 1000;

/// The slot length for the turns since `since`, every turn without it, at `now`.
pub fn slot_millis(since: Option<Timestamp>, now: Timestamp) -> i64 {
    match since {
        Some(since) if now.as_millis().saturating_sub(since.as_millis()) <= SHORT_RANGE_MILLIS => {
            SHORT_SLOT_MILLIS
        }
        _ => LONG_SLOT_MILLIS,
    }
}

/// The turns of one worker with one model for one subject: a task its task worker built, or a proposal its reviewer reviewed with that proposal's task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnGroup {
    pub agent: AgentName,
    pub role: Role,
    pub area: Option<AreaName>,
    /// The worker's state now, so a stopped worker reads as one.
    pub state: WorkerState,
    /// The model of the turns; `None` for turns that ended before Claude Code named one.
    pub model: Option<String>,
    /// The model the launch of the turns asked for; `None` without a recorded launch or for a launch that named none.
    pub launch_model: Option<String>,
    /// The task a task worker's turns built.
    pub task: Option<TaskId>,
    /// The proposal a reviewer's turns reviewed.
    pub proposal: Option<ProposalId>,
    /// The task of `task` or of `proposal`, with its title.
    pub subject: Option<(TaskId, String)>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub tokens: Tokens,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
    pub coverage: TurnCoverage,
    pub helpers: GroupHelpers,
    /// The login the turns ran on, as their launch recorded it; `None` for turns without a recorded launch.
    pub login: Option<TurnLogin>,
}

/// The host account a launch ran on. `added_at` tells an account that was removed from a later one of the same name, so usage is reconciled under the connection that actually ran it; `None` for `default`, the runtime's own login.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TurnLogin {
    pub account: AccountName,
    pub added_at: Option<Timestamp>,
}

/// The assignment at the start of a turn, not the current state of the proposal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum TurnPhase {
    Build,
    Rework,
    Review,
    Shared,
    #[default]
    Unknown,
}

/// Measured helper usage. Its dollars are part of the parent turn's cost; its tokens are not part of the turn's own token counts, which Claude Code reports for the caller's requests alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HelperUsage {
    pub calls: u64,
    pub tokens: Tokens,
}

/// A helper's measured turns in a group. `tokens` is `None` when a measured turn saw the helper's calls but not their tokens, such as a subagent's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HelperReports {
    pub reports: u64,
    pub calls: u64,
    pub tokens: Option<Tokens>,
}

/// What a group's turns tell about one kind of helper. A helper the runtime or the launch rules out is not applicable, which is not the same as a measurement that is missing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HelperStatus {
    Measured(HelperReports),
    #[default]
    Unavailable,
    NotApplicable,
}

impl HelperStatus {
    /// Measured reports win; without one, a helper that no turn of the group could use is not applicable, and any other is unavailable.
    pub fn of(reports: Option<HelperReports>, applicable: bool) -> Self {
        match reports {
            Some(reports) => Self::Measured(reports),
            None if applicable => Self::Unavailable,
            None => Self::NotApplicable,
        }
    }

    pub fn measured(self) -> Option<HelperReports> {
        match self {
            Self::Measured(reports) => Some(reports),
            Self::Unavailable | Self::NotApplicable => None,
        }
    }
}

/// One model's share of a helper's calls in one turn. `model` is `None` when the runtime did not name it; `tokens` is `None` when the calls were seen but their tokens cannot be attributed to the turn, such as the requests of a subagent, whose frames carry preliminary output counts and whose cost can land in a later result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperModel {
    pub model: Option<String>,
    pub calls: u64,
    pub tokens: Option<Tokens>,
}

/// The sum of per-model helper rows: `None` unless every row has its tokens.
pub fn helper_total(models: &[HelperModel]) -> Option<HelperUsage> {
    models.iter().try_fold(HelperUsage::default(), |sum, row| {
        Some(HelperUsage {
            calls: sum.calls.checked_add(row.calls)?,
            tokens: Tokens {
                input: sum.tokens.input.checked_add(row.tokens?.input)?,
                output: sum.tokens.output.checked_add(row.tokens?.output)?,
                cache_read: sum.tokens.cache_read.checked_add(row.tokens?.cache_read)?,
                cache_write: sum
                    .tokens
                    .cache_write
                    .checked_add(row.tokens?.cache_write)?,
            },
        })
    })
}

/// What one model did in one turn: the runtime's own per-model delta since its previous result, with its reported dollars. The advisor and subagents are in it when they use their own model; when they share the caller's model, their usage is merged into the caller's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnModel {
    pub model: String,
    pub cost_micro_usd: u64,
    pub tokens: Tokens,
    pub thinking_tokens: Option<u64>,
}

/// Whether per-model dollars account for a turn's cost: their sum may differ from `turn_micro_usd` only by the rounding of each model's dollars to micro-dollars. A turn with no model rows is not reconciled.
pub fn models_reconcile(models: &[TurnModel], turn_micro_usd: u64) -> bool {
    let Some(sum) = models
        .iter()
        .try_fold(0_u64, |sum, row| sum.checked_add(row.cost_micro_usd))
    else {
        return false;
    };
    let slack = u64::try_from(models.len()).unwrap_or(u64::MAX);
    !models.is_empty() && sum.abs_diff(turn_micro_usd) <= slack
}

/// What one helper did in one stored turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperRecord {
    /// The turn's calls are not known.
    Unknown,
    /// The turn's calls are counted but not by model.
    Counted,
    /// The turn's calls by model; nothing for a turn that provably made none.
    ByModel(Vec<HelperModel>),
}

/// The stored helper and per-model records of one turn of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnHelpers {
    pub interrupted: bool,
    /// The turn's per-model counts and dollars; empty when the split is unknown.
    pub models: Vec<TurnModel>,
    pub advisor: HelperRecord,
    pub subagent: HelperRecord,
}

/// One helper's calls by model over a group's turns, and the dollars that are its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperBreakdown {
    /// `None` when a measured turn did not name its calls by model.
    pub models: Option<Vec<HelperModel>>,
    /// `None` when the helper's dollars are not separable from the turns' other models in every turn of the group.
    pub cost_micro_usd: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupHelpers {
    pub advisor: HelperBreakdown,
    pub subagent: HelperBreakdown,
}

/// The dollars of a helper's own models in one turn. Claude Code reports dollars by model, so a helper's dollars are separable only when the caller's model has its own row, and each of the helper's models is named, has its own reconciled row, and is neither the caller's model nor a model of the other helper, whose calls must therefore be known by name too. A turn without the helper's calls owes it nothing.
pub fn helper_cost(
    models: &[TurnModel],
    executor: Option<&str>,
    own: &[HelperModel],
    other: &HelperRecord,
) -> Option<u64> {
    if own.iter().all(|row| row.calls == 0) {
        return Some(0);
    }
    let executor = executor?;
    // The caller always makes a request in its turn, so a caller without a row of its own is named differently from its model's row, which may then hold the caller's dollars too.
    if !models.iter().any(|row| row.model == executor) {
        return None;
    }
    let HelperRecord::ByModel(other) = other else {
        return None;
    };
    let mut names: Vec<&str> = Vec::new();
    for row in own.iter().filter(|row| row.calls > 0) {
        let name = row.model.as_deref()?;
        let shared = name == executor
            || other
                .iter()
                .filter(|row| row.calls > 0)
                .any(|row| row.model.as_deref().is_none_or(|other| other == name));
        if shared {
            return None;
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.iter().try_fold(0_u64, |sum, name| {
        let row = models.iter().find(|row| row.model == *name)?;
        sum.checked_add(row.cost_micro_usd)
    })
}

/// The advisor's own dollars in one turn: `None` is "not separable", never zero.
pub fn advisor_cost(
    models: &[TurnModel],
    executor: Option<&str>,
    advisor: &[HelperModel],
    subagent: &HelperRecord,
) -> Option<u64> {
    helper_cost(models, executor, advisor, subagent)
}

fn merge_models(sum: &mut Vec<HelperModel>, rows: &[HelperModel]) {
    for row in rows.iter().filter(|row| row.calls > 0) {
        match sum.iter_mut().find(|seen| seen.model == row.model) {
            Some(seen) => {
                seen.calls = seen.calls.saturating_add(row.calls);
                seen.tokens = seen.tokens.zip(row.tokens).map(|(a, b)| a.plus(b));
            }
            None => sum.push(row.clone()),
        }
    }
}

fn breakdown(
    executor: Option<&str>,
    turns: &[&TurnHelpers],
    own: fn(&TurnHelpers) -> &HelperRecord,
    other: fn(&TurnHelpers) -> &HelperRecord,
) -> HelperBreakdown {
    let mut models = Some(Vec::new());
    let mut cost = (!turns.is_empty()).then_some(0_u64);
    for turn in turns {
        match own(turn) {
            HelperRecord::Unknown => cost = None,
            HelperRecord::Counted => {
                models = None;
                cost = None;
            }
            HelperRecord::ByModel(rows) => {
                if let Some(sum) = &mut models {
                    merge_models(sum, rows);
                }
                cost = cost
                    .zip(helper_cost(&turn.models, executor, rows, other(turn)))
                    .and_then(|(sum, turn)| sum.checked_add(turn));
            }
        }
    }
    if let Some(models) = &mut models {
        models.sort_by(|a, b| a.model.cmp(&b.model));
    }
    HelperBreakdown {
        models,
        cost_micro_usd: cost,
    }
}

/// The helpers of a group whose turns ran on `executor`. An interruption is not a turn, so its helpers count for nothing; a dollar amount needs every turn of the group to have separable helper dollars.
pub fn group_helpers(executor: Option<&str>, turns: &[TurnHelpers]) -> GroupHelpers {
    let turns: Vec<&TurnHelpers> = turns.iter().filter(|turn| !turn.interrupted).collect();
    GroupHelpers {
        advisor: breakdown(executor, &turns, |t| &t.advisor, |t| &t.subagent),
        subagent: breakdown(executor, &turns, |t| &t.subagent, |t| &t.advisor),
    }
}

/// Why a task worker reworked, read at the start of its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReworkCause {
    /// The review asked for changes.
    Changes,
    /// The checks failed.
    Checks,
    Both,
}

/// The class of fix of the rework taxonomy that stored rows prove for a group of turns: the version's checks failed, or the version only moved a reviewed change onto a newer main. The other classes (missing acceptance, wrong implementation, missing test, documentation, repository convention and unnecessary complexity) need the reviewer's own classification, which fold does not record, so a fix the review asked for is `ReviewRequested`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FixClass {
    FailedCheck,
    /// Moving a reviewed implementation onto a newer main, not changing it.
    IntegrationConflict,
    /// The review asked for changes, with or without failed checks; which class they are is the reviewer's to say.
    ReviewRequested,
}

/// What kind of review a review turn did, from the version it reviewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    Initial,
    Revision,
    /// A version that only resolved an integration conflict onto a newer main.
    ConflictOnly,
}

/// Facts of the proposal version a group's turns worked on, which never change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VersionFacts {
    pub conflict_only: bool,
    /// How many versions of the proposal a reviewer made with a fix.
    pub reviewer_fix_versions: u64,
}

/// Coverage of a group. A reported equivalent may include an interrupted turn;
/// token and helper counts, like the group's `turns`, exclude interruptions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnCoverage {
    pub runtime: Option<Runtime>,
    pub phase: TurnPhase,
    pub owner: Option<(GoalId, u32, MilestoneId)>,
    /// The goal whose published plan holds the subject task. It places the subject's turns that have no recorded owner, and never moves an owned turn.
    pub subject_goal: Option<GoalId>,
    pub revision: Option<(ProposalId, u32)>,
    /// The facts of the version of `revision`.
    pub version: VersionFacts,
    /// Set only for rework; `None` for rework recorded before causes were.
    pub rework_cause: Option<ReworkCause>,
    pub interrupted: u64,
    pub cost_reports: u64,
    pub token_reports: u64,
    /// The turns that reported how many requests the worker's own model made; `model_calls` adds up those requests.
    pub call_reports: u64,
    pub model_calls: u64,
    pub advisor: HelperStatus,
    pub subagent: HelperStatus,
}

/// The tokens of turns, each turn's own from the usage Claude Code reported for it, so a resumed session counts none twice. A stop's interrupt adds none, as it adds no turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    /// Every token the model read or wrote: the input, the cache reads and writes, and the output.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            output: self.output.saturating_add(other.output),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self.cache_write.saturating_add(other.cache_write),
        }
    }
}

/// A sum of turns: their cost and tokens, how many there were and how many workers ran them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Amount {
    pub cost_micro_usd: u64,
    pub tokens: Tokens,
    pub turns: u64,
    pub workers: u64,
}

/// One worker's turns in the range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerCost {
    pub agent: AgentName,
    pub role: Role,
    pub area: Option<AreaName>,
    pub state: WorkerState,
    /// The model of the worker's newest turn.
    pub model: Option<String>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub tokens: Tokens,
}

/// What one task cost: `build` is the turns of its task workers, `review` the turns of the reviewers of its proposals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCost {
    pub task: TaskId,
    pub title: String,
    /// The area of the task workers that built it; `None` while only reviewers worked on it.
    pub area: Option<AreaName>,
    pub build_micro_usd: u64,
    pub review_micro_usd: u64,
    pub tokens: Tokens,
    pub turns: u64,
}

impl TaskCost {
    pub fn total_micro_usd(&self) -> u64 {
        self.build_micro_usd.saturating_add(self.review_micro_usd)
    }
}

/// What a project's workers cost in a range, split as the cost view shows it. Every split adds up to `total`, except `tasks`, which leaves out the turns of no task.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CostReport {
    pub total: Amount,
    /// The end of the oldest turn in the range; `None` without a turn.
    pub first_turn_at: Option<Timestamp>,
    /// Every role in [`Role::ALL`] order, a role without a turn with nothing.
    pub by_role: Vec<(Role, Amount)>,
    /// The areas of the leads and the task workers, and `None` for the review lead, the reviewers and the supervised main, who work for every area; the most expensive first.
    pub by_area: Vec<(Option<AreaName>, Amount)>,
    /// The most expensive first.
    pub by_model: Vec<(Option<String>, Amount)>,
    /// The most expensive first, then by name.
    pub workers: Vec<WorkerCost>,
    /// The most expensive first, then by task number.
    pub tasks: Vec<TaskCost>,
}

impl TurnGroup {
    /// The area a turn counts for in the split by area: reviewers and the review lead review every area's work, and the supervised main plans for all of them, so they have none.
    pub fn report_area(&self) -> Option<&AreaName> {
        match self.role {
            Role::ReviewLead | Role::Reviewer | Role::Main => None,
            Role::AreaLead | Role::TaskWorker => self.area.as_ref(),
        }
    }

    /// The part of its task's cost the turns are: a turn bound to a proposal reviewed it, any other built it.
    pub fn part(&self) -> CostPart {
        if self.proposal.is_some() {
            CostPart::Review
        } else {
            CostPart::Build
        }
    }
}

/// Adds the group to the amount of `key`, counting each worker once per key.
fn add<K: Ord>(sums: &mut BTreeMap<K, Sum>, key: K, group: &TurnGroup) {
    sums.entry(key).or_default().add(group);
}

fn amounts<K: Ord>(sums: BTreeMap<K, Sum>) -> Vec<(K, Amount)> {
    let mut list: Vec<(K, Amount)> = sums
        .into_iter()
        .map(|(key, sum)| (key, sum.amount))
        .collect();
    list.sort_by_key(|(_, amount)| std::cmp::Reverse(amount.cost_micro_usd));
    list
}

/// The login part that ran turns: a host account, the runtime whose login of it ran them, and the provider of their model, which an account holds a login for each of.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoginPart {
    pub login: TurnLogin,
    pub runtime: Runtime,
    /// `None` for an omp model without a provider.
    pub provider: Option<String>,
}

/// What one login part ran: its amount, and whether that amount is known. `cost_reported` is false when the part has turns and none of them reported a cost, so its cost is unknown rather than zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginUsage {
    pub part: LoginPart,
    pub amount: Amount,
    pub cost_reported: bool,
}

/// Sums `groups` by the login part that ran them, the most expensive first. A group without a recorded launch is left out: no connection is known to have run it.
pub fn by_login(groups: &[TurnGroup]) -> Vec<LoginUsage> {
    let mut sums = BTreeMap::new();
    // The cost reports of each part's turns, and how many turns could have reported one.
    let mut reports: BTreeMap<LoginPart, (u64, u64)> = BTreeMap::new();
    for group in groups {
        let (Some(login), Some(runtime)) = (&group.login, group.coverage.runtime) else {
            continue;
        };
        let part = LoginPart {
            login: login.clone(),
            runtime,
            provider: runtime
                .provider_of(group.model.as_deref())
                .map(str::to_owned),
        };
        let (reported, expected) = reports.entry(part.clone()).or_default();
        *reported = reported.saturating_add(group.coverage.cost_reports);
        *expected = expected
            .saturating_add(group.turns)
            .saturating_add(group.coverage.interrupted);
        add(&mut sums, part, group);
    }
    amounts(sums)
        .into_iter()
        .map(|(part, amount)| {
            let (reported, expected) = reports.get(&part).copied().unwrap_or_default();
            LoginUsage {
                part,
                amount,
                cost_reported: reported > 0 || expected == 0,
            }
        })
        .collect()
}

/// Sums `groups`, the turns of one range, into the totals and splits of the cost view.
pub fn report(groups: &[TurnGroup]) -> CostReport {
    let mut total = BTreeMap::new();
    let mut roles = BTreeMap::new();
    let mut areas = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut workers: BTreeMap<AgentName, (WorkerCost, Timestamp)> = BTreeMap::new();
    let mut tasks: BTreeMap<TaskId, TaskCost> = BTreeMap::new();
    for group in groups {
        add(&mut total, (), group);
        add(&mut roles, group.role, group);
        add(&mut areas, group.report_area().cloned(), group);
        add(&mut models, group.model.clone(), group);
        let (worker, newest) = workers.entry(group.agent.clone()).or_insert_with(|| {
            (
                WorkerCost {
                    agent: group.agent.clone(),
                    role: group.role,
                    area: group.area.clone(),
                    state: group.state,
                    model: group.model.clone(),
                    turns: 0,
                    cost_micro_usd: 0,
                    tokens: Tokens::default(),
                },
                group.last_at,
            )
        });
        worker.turns = worker.turns.saturating_add(group.turns);
        worker.cost_micro_usd = worker.cost_micro_usd.saturating_add(group.cost_micro_usd);
        worker.tokens = worker.tokens.plus(group.tokens);
        if group.last_at > *newest {
            *newest = group.last_at;
            worker.model = group.model.clone();
        }
        if let Some((task, title)) = &group.subject {
            let entry = tasks.entry(*task).or_insert_with(|| TaskCost {
                task: *task,
                title: title.clone(),
                area: None,
                build_micro_usd: 0,
                review_micro_usd: 0,
                tokens: Tokens::default(),
                turns: 0,
            });
            entry.turns = entry.turns.saturating_add(group.turns);
            entry.tokens = entry.tokens.plus(group.tokens);
            match group.part() {
                CostPart::Review => {
                    entry.review_micro_usd =
                        entry.review_micro_usd.saturating_add(group.cost_micro_usd);
                }
                CostPart::Build => {
                    entry.build_micro_usd =
                        entry.build_micro_usd.saturating_add(group.cost_micro_usd);
                    if entry.area.is_none() {
                        entry.area = group.area.clone();
                    }
                }
            }
        }
    }
    let mut workers: Vec<WorkerCost> = workers.into_values().map(|(worker, _)| worker).collect();
    workers.sort_by(|a, b| {
        b.cost_micro_usd
            .cmp(&a.cost_micro_usd)
            .then_with(|| a.agent.cmp(&b.agent))
    });
    let mut tasks: Vec<TaskCost> = tasks.into_values().collect();
    tasks.sort_by(|a, b| {
        b.total_micro_usd()
            .cmp(&a.total_micro_usd())
            .then_with(|| a.task.cmp(&b.task))
    });
    let roles = amounts(roles);
    CostReport {
        total: total.remove(&()).map(|sum| sum.amount).unwrap_or_default(),
        first_turn_at: groups.iter().map(|group| group.first_at).min(),
        by_role: Role::ALL
            .into_iter()
            .map(|role| {
                let amount = roles
                    .iter()
                    .find(|(known, _)| *known == role)
                    .map(|(_, amount)| *amount)
                    .unwrap_or_default();
                (role, amount)
            })
            .collect(),
        by_area: amounts(areas),
        by_model: amounts(models),
        workers,
        tasks,
    }
}

/// A sum of groups that counts each worker once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Sum {
    amount: Amount,
    agents: Vec<AgentName>,
}

impl Sum {
    fn add(&mut self, group: &TurnGroup) {
        self.amount.cost_micro_usd = self
            .amount
            .cost_micro_usd
            .saturating_add(group.cost_micro_usd);
        self.amount.tokens = self.amount.tokens.plus(group.tokens);
        self.amount.turns = self.amount.turns.saturating_add(group.turns);
        if !self.agents.contains(&group.agent) {
            self.agents.push(group.agent.clone());
            self.amount.workers += 1;
        }
    }
}

/// Where a group's cost belongs: the goal version and milestone of the task it worked on, the shared work of leads, the main agent and batches, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Milestone(GoalId, u32, MilestoneId),
    Shared,
    Unattributed,
}

impl TurnGroup {
    /// Shared work is shared even when a record names an owner, so a batch is never multiplied by the tasks it touched; any other turn belongs to the owner recorded at its start, or to none.
    pub fn owner(&self) -> Owner {
        match (self.coverage.phase, self.coverage.owner) {
            (TurnPhase::Shared, _) => Owner::Shared,
            (_, Some((goal, version, milestone))) => Owner::Milestone(goal, version, milestone),
            (_, None) => Owner::Unattributed,
        }
    }
}

/// A range's cost by owner. `owned`, `shared` and `unattributed` add up to the report's total cost, tokens and turns; their worker counts overlap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attribution {
    /// By goal, goal version and milestone, in that order.
    pub owned: Vec<((GoalId, u32, MilestoneId), Amount)>,
    pub shared: Amount,
    pub unattributed: Amount,
}

pub fn attribution(groups: &[TurnGroup]) -> Attribution {
    let mut owned: BTreeMap<(GoalId, u32, MilestoneId), Sum> = BTreeMap::new();
    let mut shared = Sum::default();
    let mut unattributed = Sum::default();
    for group in groups {
        match group.owner() {
            Owner::Milestone(goal, version, milestone) => {
                owned
                    .entry((goal, version, milestone))
                    .or_default()
                    .add(group);
            }
            Owner::Shared => shared.add(group),
            Owner::Unattributed => unattributed.add(group),
        }
    }
    Attribution {
        owned: owned
            .into_iter()
            .map(|(key, sum)| (key, sum.amount))
            .collect(),
        shared: shared.amount,
        unattributed: unattributed.amount,
    }
}

/// The rework of a set of turns by its cause; `unknown` holds rework recorded before causes were.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReworkSplit {
    pub changes: Amount,
    pub checks: Amount,
    pub both: Amount,
    pub unknown: Amount,
}

/// The reviews of a set of turns by the kind of version they reviewed; `unknown` holds reviews without a recorded version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReviewSplit {
    pub initial: Amount,
    pub revision: Amount,
    pub conflict_only: Amount,
    pub unknown: Amount,
}

/// What one task's work cost by phase. Build turns come before the task has a version, so they belong to the task and not to one of its proposals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRework {
    pub task: TaskId,
    pub title: String,
    /// The work before the first version.
    pub build: Amount,
    pub rework: ReworkSplit,
    pub review: ReviewSplit,
    /// The task's proposals that the turns reworked or reviewed, in number order.
    pub proposals: Vec<ProposalId>,
    /// The versions of those proposals that a reviewer made with a fix: a count of versions, not of dollars.
    pub reviewer_fix_versions: u64,
}

/// The build, rework and review of a range's task work. Each split adds up to the report's amount of its phase.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReworkReport {
    /// The most expensive rework first, then by task number.
    pub tasks: Vec<TaskRework>,
    pub build: Amount,
    pub rework: ReworkSplit,
    pub review: ReviewSplit,
    pub reviewer_fix_versions: u64,
}

impl ReworkSplit {
    pub fn total(&self) -> u64 {
        [self.changes, self.checks, self.both, self.unknown]
            .iter()
            .fold(0_u64, |sum, part| sum.saturating_add(part.cost_micro_usd))
    }
}

impl ReviewSplit {
    pub fn total(&self) -> u64 {
        [
            self.initial,
            self.revision,
            self.conflict_only,
            self.unknown,
        ]
        .iter()
        .fold(0_u64, |sum, part| sum.saturating_add(part.cost_micro_usd))
    }
}

impl TurnGroup {
    /// The [`FixClass`] of a rework group by its cause, and of a review group that reviewed a version that only resolved an integration conflict; `None` for other turns and for rework recorded before causes were.
    pub fn fix_class(&self) -> Option<FixClass> {
        match self.coverage.phase {
            TurnPhase::Rework => Some(match self.coverage.rework_cause? {
                ReworkCause::Checks => FixClass::FailedCheck,
                ReworkCause::Changes | ReworkCause::Both => FixClass::ReviewRequested,
            }),
            TurnPhase::Review => (self.review_kind()? == ReviewKind::ConflictOnly)
                .then_some(FixClass::IntegrationConflict),
            TurnPhase::Build | TurnPhase::Shared | TurnPhase::Unknown => None,
        }
    }

    /// The kind of the version a review group reviewed: a group of another phase has none, and a version of another proposal than the group's own is no record of it.
    pub fn review_kind(&self) -> Option<ReviewKind> {
        if self.coverage.phase != TurnPhase::Review {
            return None;
        }
        let (proposal, version) = self.coverage.revision?;
        if self.proposal != Some(proposal) {
            return None;
        }
        Some(if self.coverage.version.conflict_only {
            ReviewKind::ConflictOnly
        } else if version == 1 {
            ReviewKind::Initial
        } else {
            ReviewKind::Revision
        })
    }
}

#[derive(Default)]
struct TaskSums {
    title: String,
    build: Sum,
    rework: [Sum; 4],
    review: [Sum; 4],
    proposals: BTreeMap<ProposalId, u64>,
}

fn rework_index(cause: Option<ReworkCause>) -> usize {
    match cause {
        Some(ReworkCause::Changes) => 0,
        Some(ReworkCause::Checks) => 1,
        Some(ReworkCause::Both) => 2,
        None => 3,
    }
}

fn review_index(kind: Option<ReviewKind>) -> usize {
    match kind {
        Some(ReviewKind::Initial) => 0,
        Some(ReviewKind::Revision) => 1,
        Some(ReviewKind::ConflictOnly) => 2,
        None => 3,
    }
}

fn rework_split(sums: &[Sum; 4]) -> ReworkSplit {
    ReworkSplit {
        changes: sums[0].amount,
        checks: sums[1].amount,
        both: sums[2].amount,
        unknown: sums[3].amount,
    }
}

fn review_split(sums: &[Sum; 4]) -> ReviewSplit {
    ReviewSplit {
        initial: sums[0].amount,
        revision: sums[1].amount,
        conflict_only: sums[2].amount,
        unknown: sums[3].amount,
    }
}

/// Splits the build, rework and review groups of `groups` by task, by rework cause and by review kind. Shared work and turns of an unknown phase are no task's.
pub fn rework_report(groups: &[TurnGroup]) -> ReworkReport {
    let mut tasks: BTreeMap<TaskId, TaskSums> = BTreeMap::new();
    let mut build = Sum::default();
    let mut rework: [Sum; 4] = Default::default();
    let mut review: [Sum; 4] = Default::default();
    for group in groups {
        let Some((task, title)) = &group.subject else {
            continue;
        };
        let entry = || TaskSums {
            title: title.clone(),
            ..TaskSums::default()
        };
        match group.coverage.phase {
            TurnPhase::Build => {
                build.add(group);
                tasks.entry(*task).or_insert_with(entry).build.add(group);
            }
            TurnPhase::Rework => {
                let index = rework_index(group.coverage.rework_cause);
                rework[index].add(group);
                let sums = tasks.entry(*task).or_insert_with(entry);
                sums.rework[index].add(group);
                if let Some((proposal, _)) = group.coverage.revision {
                    let fixes = sums.proposals.entry(proposal).or_default();
                    *fixes = (*fixes).max(group.coverage.version.reviewer_fix_versions);
                }
            }
            TurnPhase::Review => {
                let kind = group.review_kind();
                let index = review_index(kind);
                review[index].add(group);
                let sums = tasks.entry(*task).or_insert_with(entry);
                sums.review[index].add(group);
                if let Some(proposal) = group.proposal {
                    let fixes = sums.proposals.entry(proposal).or_default();
                    if kind.is_some() {
                        *fixes = (*fixes).max(group.coverage.version.reviewer_fix_versions);
                    }
                }
            }
            TurnPhase::Shared | TurnPhase::Unknown => {}
        }
    }
    let mut rows: Vec<TaskRework> = tasks
        .into_iter()
        .map(|(task, sums)| TaskRework {
            task,
            title: sums.title,
            build: sums.build.amount,
            rework: rework_split(&sums.rework),
            review: review_split(&sums.review),
            reviewer_fix_versions: sums.proposals.values().sum(),
            proposals: sums.proposals.into_keys().collect(),
        })
        .collect();
    rows.sort_by(|a, b| {
        b.rework
            .total()
            .cmp(&a.rework.total())
            .then_with(|| a.task.cmp(&b.task))
    });
    ReworkReport {
        reviewer_fix_versions: rows.iter().map(|row| row.reviewer_fix_versions).sum(),
        tasks: rows,
        build: build.amount,
        rework: rework_split(&rework),
        review: review_split(&review),
    }
}

/// What a goal's work cost: the groups of one goal, its own and those of its tasks with no recorded owner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalCostReport {
    /// `owned_total` and `unattributed_total` added up, each worker counted once.
    pub total: Amount,
    /// By goal version, milestone and phase, in that order.
    pub owned: Vec<((u32, MilestoneId, TurnPhase), Amount)>,
    pub owned_total: Amount,
    /// The goal's tasks whose turns have no recorded owner, the most expensive first.
    pub unattributed: Vec<(TaskId, String, Amount)>,
    pub unattributed_total: Amount,
    pub rework: ReworkReport,
    /// When the earliest and the latest of the goal's turns ended; `None` without a turn.
    pub first_turn_at: Option<Timestamp>,
    pub last_turn_at: Option<Timestamp>,
}

impl TurnGroup {
    /// Whether the group is part of `goal`'s cost: its recorded owner is the goal, or it has no owner and its subject is a task of the goal. Shared work is in no goal, so no group is in two goals.
    pub fn in_goal(&self, goal: GoalId) -> bool {
        match self.owner() {
            Owner::Milestone(owner, _, _) => owner == goal,
            Owner::Unattributed => {
                self.subject.is_some() && self.coverage.subject_goal == Some(goal)
            }
            Owner::Shared => false,
        }
    }
}

/// Sums the groups of `goal`; every other group is left out, so a caller can pass a wider range.
pub fn goal_report(goal: GoalId, groups: &[TurnGroup]) -> GoalCostReport {
    let mut owned: BTreeMap<(u32, MilestoneId, TurnPhase), Sum> = BTreeMap::new();
    let mut owned_total = Sum::default();
    let mut unattributed: BTreeMap<TaskId, (String, Sum)> = BTreeMap::new();
    let mut unattributed_total = Sum::default();
    let mut total = Sum::default();
    let mut mine = Vec::new();
    for group in groups.iter().filter(|group| group.in_goal(goal)) {
        match group.owner() {
            Owner::Milestone(_, version, milestone) => {
                owned
                    .entry((version, milestone, group.coverage.phase))
                    .or_default()
                    .add(group);
                owned_total.add(group);
            }
            Owner::Unattributed => {
                let Some((task, title)) = &group.subject else {
                    continue;
                };
                unattributed
                    .entry(*task)
                    .or_insert_with(|| (title.clone(), Sum::default()))
                    .1
                    .add(group);
                unattributed_total.add(group);
            }
            Owner::Shared => continue,
        }
        total.add(group);
        mine.push(group.clone());
    }
    let mut unattributed: Vec<(TaskId, String, Amount)> = unattributed
        .into_iter()
        .map(|(task, (title, sum))| (task, title, sum.amount))
        .collect();
    unattributed.sort_by(|a, b| {
        b.2.cost_micro_usd
            .cmp(&a.2.cost_micro_usd)
            .then_with(|| a.0.cmp(&b.0))
    });
    GoalCostReport {
        total: total.amount,
        owned: owned
            .into_iter()
            .map(|(key, sum)| (key, sum.amount))
            .collect(),
        owned_total: owned_total.amount,
        unattributed,
        unattributed_total: unattributed_total.amount,
        first_turn_at: mine.iter().map(|group| group.first_at).min(),
        last_turn_at: mine.iter().map(|group| group.last_at).max(),
        rework: rework_report(&mine),
    }
}

/// Which part of a task's cost a worker's turns are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostPart {
    /// A task worker built the task.
    Build,
    /// A reviewer reviewed a proposal of the task.
    Review,
}

/// One worker's turns for one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorkerCost {
    pub agent: AgentName,
    pub role: Role,
    pub part: CostPart,
    /// The model of the worker's newest turn for the task.
    pub model: Option<String>,
    /// The proposals of the task a reviewer reviewed, in number order; empty for a build.
    pub proposals: Vec<ProposalId>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub tokens: Tokens,
}

/// What one task cost, with one row per worker: the builds first, then the reviews, each in the order the workers first worked on it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskCostReport {
    pub build_micro_usd: u64,
    pub review_micro_usd: u64,
    pub tokens: Tokens,
    pub turns: u64,
    pub workers: Vec<TaskWorkerCost>,
}

/// Sums `groups`, every turn that built one task or reviewed one of its proposals.
pub fn task_report(groups: &[TurnGroup]) -> TaskCostReport {
    let mut report = TaskCostReport::default();
    let mut rows: Vec<(TaskWorkerCost, Timestamp, Timestamp)> = Vec::new();
    for group in groups {
        let part = group.part();
        match part {
            CostPart::Build => {
                report.build_micro_usd =
                    report.build_micro_usd.saturating_add(group.cost_micro_usd);
            }
            CostPart::Review => {
                report.review_micro_usd =
                    report.review_micro_usd.saturating_add(group.cost_micro_usd);
            }
        }
        report.turns = report.turns.saturating_add(group.turns);
        report.tokens = report.tokens.plus(group.tokens);
        let index = match rows
            .iter()
            .position(|(row, _, _)| row.agent == group.agent && row.part == part)
        {
            Some(index) => index,
            None => {
                rows.push((
                    TaskWorkerCost {
                        agent: group.agent.clone(),
                        role: group.role,
                        part,
                        model: group.model.clone(),
                        proposals: Vec::new(),
                        turns: 0,
                        cost_micro_usd: 0,
                        tokens: Tokens::default(),
                    },
                    group.first_at,
                    group.last_at,
                ));
                rows.len() - 1
            }
        };
        let (row, first, last) = &mut rows[index];
        row.turns = row.turns.saturating_add(group.turns);
        row.cost_micro_usd = row.cost_micro_usd.saturating_add(group.cost_micro_usd);
        row.tokens = row.tokens.plus(group.tokens);
        if let Some(proposal) = group.proposal
            && !row.proposals.contains(&proposal)
        {
            row.proposals.push(proposal);
            row.proposals.sort();
        }
        *first = (*first).min(group.first_at);
        if group.last_at > *last {
            *last = group.last_at;
            row.model = group.model.clone();
        }
    }
    rows.sort_by(|a, b| {
        (a.0.part == CostPart::Review)
            .cmp(&(b.0.part == CostPart::Review))
            .then_with(|| a.1.cmp(&b.1))
    });
    report.workers = rows.into_iter().map(|(row, _, _)| row).collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn group(agent: &str, role: Role, area: Option<&str>, cost: u64) -> TurnGroup {
        TurnGroup {
            agent: AgentName::parse(agent).unwrap(),
            role,
            area: area.map(|area| AreaName::parse(area).unwrap()),
            state: WorkerState::Idle,
            model: Some("sonnet".to_owned()),
            launch_model: None,
            task: None,
            proposal: None,
            subject: None,
            turns: 1,
            cost_micro_usd: cost,
            tokens: tokens(1),
            first_at: at(10),
            last_at: at(20),
            coverage: TurnCoverage::default(),
            helpers: GroupHelpers::default(),
            login: None,
        }
    }

    #[test]
    fn usage_by_login_follows_the_launch_and_leaves_out_turns_without_one() {
        let login = |name: &str, added: Option<i64>| TurnLogin {
            account: AccountName::parse(name).unwrap(),
            added_at: added.map(at),
        };
        let ran = |mut group: TurnGroup, runtime, model: &str, on: Option<TurnLogin>| {
            group.coverage.runtime = Some(runtime);
            group.model = Some(model.to_owned());
            group.login = on;
            group
        };
        let groups = [
            ran(
                group("a", Role::TaskWorker, Some("web"), 5),
                Runtime::Claude,
                "sonnet",
                Some(login("work-a", Some(1))),
            ),
            ran(
                group("b", Role::TaskWorker, Some("web"), 2),
                Runtime::Claude,
                "opus",
                Some(login("work-a", Some(1))),
            ),
            ran(
                group("a", Role::TaskWorker, Some("web"), 1),
                Runtime::Claude,
                "sonnet",
                Some(login("work-a", Some(9))),
            ),
            ran(
                group("r", Role::Reviewer, None, 4),
                Runtime::Omp,
                "openai-codex/gpt-6.4",
                Some(login("work-a", Some(1))),
            ),
            ran(
                group("c", Role::TaskWorker, Some("web"), 3),
                Runtime::Claude,
                "sonnet",
                Some(login("default", None)),
            ),
            group("d", Role::TaskWorker, Some("web"), 100),
        ];
        type Row = (String, Option<i64>, &'static str, Option<String>, u64, u64);
        let split: Vec<Row> = by_login(&groups)
            .into_iter()
            .map(|usage| {
                (
                    usage.part.login.account.to_string(),
                    usage.part.login.added_at.map(Timestamp::as_millis),
                    usage.part.runtime.as_str(),
                    usage.part.provider,
                    usage.amount.cost_micro_usd,
                    usage.amount.workers,
                )
            })
            .collect();
        assert_eq!(
            split,
            [
                (
                    "work-a".to_owned(),
                    Some(1),
                    "claude",
                    Some("anthropic".to_owned()),
                    7,
                    2
                ),
                (
                    "work-a".to_owned(),
                    Some(1),
                    "omp",
                    Some("openai-codex".to_owned()),
                    4,
                    1
                ),
                (
                    "default".to_owned(),
                    None,
                    "claude",
                    Some("anthropic".to_owned()),
                    3,
                    1
                ),
                (
                    "work-a".to_owned(),
                    Some(9),
                    "claude",
                    Some("anthropic".to_owned()),
                    1,
                    1
                ),
            ],
            "an account added again is another login, and a turn without a launch has none"
        );
    }

    #[test]
    fn a_logins_cost_is_known_only_when_one_of_its_turns_reported_it() {
        let on = |name: &str, reports: u64| {
            let mut ran = group("a", Role::TaskWorker, None, 0);
            ran.coverage.runtime = Some(Runtime::Claude);
            ran.coverage.cost_reports = reports;
            ran.login = Some(TurnLogin {
                account: AccountName::parse(name).unwrap(),
                added_at: Some(at(1)),
            });
            ran
        };
        let known: Vec<(String, bool)> =
            by_login(&[on("work-a", 0), on("work-a", 1), on("work-b", 0)])
                .into_iter()
                .map(|usage| (usage.part.login.account.to_string(), usage.cost_reported))
                .collect();
        assert_eq!(
            known,
            [("work-a".to_owned(), true), ("work-b".to_owned(), false)],
            "a turn that reported no cost leaves the amount unknown, not zero"
        );
    }

    fn built(mut group: TurnGroup, task: u32, title: &str) -> TurnGroup {
        let task = TaskId::from_number(task).unwrap();
        group.task = Some(task);
        group.subject = Some((task, title.to_owned()));
        group
    }

    fn reviewed(mut group: TurnGroup, proposal: u32, task: u32, title: &str) -> TurnGroup {
        group.proposal = ProposalId::from_number(proposal);
        group.subject = Some((TaskId::from_number(task).unwrap(), title.to_owned()));
        group
    }

    #[test]
    fn a_group_reports_the_part_and_area_that_the_totals_use() {
        let build = built(
            group("web-worker", Role::TaskWorker, Some("web"), 1),
            1,
            "A",
        );
        assert_eq!(build.part(), CostPart::Build);
        assert_eq!(build.report_area(), area("web").as_ref());
        let review = reviewed(
            group("reviewer-1", Role::Reviewer, Some("web"), 1),
            3,
            1,
            "A",
        );
        assert_eq!(review.part(), CostPart::Review);
        assert_eq!(review.report_area(), None);
        let bound_lead = reviewed(group("review", Role::ReviewLead, None, 1), 3, 1, "A");
        assert_eq!(bound_lead.part(), CostPart::Review);
        assert_eq!(
            group("main", Role::Main, Some("web"), 1).report_area(),
            None
        );
    }

    /// The tokens of `turns` groups of [`group`].
    fn tokens(turns: u64) -> Tokens {
        Tokens {
            input: turns,
            output: 2 * turns,
            cache_read: 30 * turns,
            cache_write: 4 * turns,
        }
    }

    fn area(name: &str) -> Option<AreaName> {
        Some(AreaName::parse(name).unwrap())
    }

    #[test]
    fn a_turn_costs_what_the_sessions_total_grew_by() {
        assert_eq!(session_turn(2970, 0), (2970, 2970));
        assert_eq!(session_turn(6514, 6136), (378, 6514));
        assert_eq!(session_turn(6136, 6136), (0, 6136));
        assert_eq!(session_turn(0, 6136), (0, 6136));
        assert_eq!(session_turn(300, 6136), (300, 300));
    }

    #[test]
    fn a_range_of_a_week_has_quarter_hour_slots_and_a_longer_one_hours() {
        let now = at(30 * 24 * 60 * 60 * 1000);
        let before = |millis: i64| Some(at(now.as_millis() - millis));
        assert_eq!(slot_millis(before(60_000), now), SHORT_SLOT_MILLIS);
        assert_eq!(
            slot_millis(before(SHORT_RANGE_MILLIS), now),
            SHORT_SLOT_MILLIS
        );
        assert_eq!(
            slot_millis(before(SHORT_RANGE_MILLIS + 1), now),
            LONG_SLOT_MILLIS
        );
        assert_eq!(slot_millis(None, now), LONG_SLOT_MILLIS);
    }

    #[test]
    fn no_turns_cost_nothing_and_every_role_is_listed() {
        let report = report(&[]);
        assert_eq!(report.total, Amount::default());
        assert_eq!(report.first_turn_at, None);
        assert_eq!(
            report.by_role,
            Role::ALL
                .into_iter()
                .map(|role| (role, Amount::default()))
                .collect::<Vec<_>>()
        );
        assert!(report.by_area.is_empty() && report.workers.is_empty() && report.tasks.is_empty());
    }

    #[test]
    fn the_splits_add_up_and_reviews_have_no_area() {
        let mut later = built(
            group("web-worker", Role::TaskWorker, Some("web"), 300),
            2,
            "two",
        );
        later.model = Some("opus".to_owned());
        later.first_at = at(5);
        later.last_at = at(40);
        let groups = [
            group("web-lead", Role::AreaLead, Some("web"), 100),
            built(
                group("web-worker", Role::TaskWorker, Some("web"), 200),
                1,
                "one",
            ),
            later,
            built(
                group("api-worker", Role::TaskWorker, Some("api"), 50),
                3,
                "three",
            ),
            reviewed(group("reviewer-1", Role::Reviewer, None, 80), 7, 1, "one"),
            group("review-lead", Role::ReviewLead, None, 20),
        ];
        let report = report(&groups);
        assert_eq!(
            report.total,
            Amount {
                cost_micro_usd: 750,
                tokens: tokens(6),
                turns: 6,
                workers: 5
            }
        );
        assert_eq!(report.first_turn_at, Some(at(5)));
        let role = |role: Role| {
            report
                .by_role
                .iter()
                .find(|(known, _)| *known == role)
                .unwrap()
                .1
        };
        assert_eq!(
            role(Role::TaskWorker),
            Amount {
                cost_micro_usd: 550,
                tokens: tokens(3),
                turns: 3,
                workers: 2
            }
        );
        assert_eq!(role(Role::ReviewLead).cost_micro_usd, 20);
        assert_eq!(
            report.by_area,
            [
                (
                    area("web"),
                    Amount {
                        cost_micro_usd: 600,
                        tokens: tokens(3),
                        turns: 3,
                        workers: 2
                    }
                ),
                (
                    None,
                    Amount {
                        cost_micro_usd: 100,
                        tokens: tokens(2),
                        turns: 2,
                        workers: 2
                    }
                ),
                (
                    area("api"),
                    Amount {
                        cost_micro_usd: 50,
                        tokens: tokens(1),
                        turns: 1,
                        workers: 1
                    }
                ),
            ]
        );
        assert_eq!(
            report.by_model,
            [
                (
                    Some("sonnet".to_owned()),
                    Amount {
                        cost_micro_usd: 450,
                        tokens: tokens(5),
                        turns: 5,
                        workers: 5
                    }
                ),
                (
                    Some("opus".to_owned()),
                    Amount {
                        cost_micro_usd: 300,
                        tokens: tokens(1),
                        turns: 1,
                        workers: 1
                    }
                ),
            ]
        );
        let worker = &report.workers[0];
        assert_eq!(
            (worker.agent.as_str(), worker.turns, worker.cost_micro_usd),
            ("web-worker", 2, 500)
        );
        assert_eq!(
            worker.model.as_deref(),
            Some("opus"),
            "the newest turn's model"
        );
        let tasks: Vec<(String, u64, u64, Option<AreaName>)> = report
            .tasks
            .iter()
            .map(|task| {
                (
                    task.task.to_string(),
                    task.build_micro_usd,
                    task.review_micro_usd,
                    task.area.clone(),
                )
            })
            .collect();
        assert_eq!(
            tasks,
            [
                ("T-2".to_owned(), 300, 0, area("web")),
                ("T-1".to_owned(), 200, 80, area("web")),
                ("T-3".to_owned(), 50, 0, area("api")),
            ]
        );
        assert_eq!(report.tasks[1].total_micro_usd(), 280);
        assert_eq!(report.tasks[1].tokens, tokens(2));
        assert_eq!(report.workers[0].tokens, tokens(2));
        assert_eq!(tokens(2).total(), 74);
        assert_eq!(report.tasks[1].turns, 2);
    }

    #[test]
    fn equal_costs_keep_a_stable_order() {
        let groups = [
            built(group("b", Role::TaskWorker, Some("web"), 10), 2, "two"),
            built(group("a", Role::TaskWorker, Some("web"), 10), 1, "one"),
        ];
        let report = report(&groups);
        let names: Vec<&str> = report.workers.iter().map(|w| w.agent.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        let tasks: Vec<String> = report.tasks.iter().map(|t| t.task.to_string()).collect();
        assert_eq!(tasks, ["T-1", "T-2"]);
    }

    #[test]
    fn a_task_reviewed_before_it_was_built_has_no_area_until_a_build() {
        let only_review = report(&[reviewed(group("r", Role::Reviewer, None, 5), 4, 1, "one")]);
        assert_eq!(only_review.tasks[0].area, None);
        assert_eq!(only_review.tasks[0].build_micro_usd, 0);
    }

    #[test]
    fn a_tasks_cost_lists_its_builders_then_its_reviewers() {
        let mut second = built(
            group("web-worker", Role::TaskWorker, Some("web"), 30),
            1,
            "one",
        );
        second.model = Some("opus".to_owned());
        second.last_at = at(90);
        let mut early_review = reviewed(group("reviewer-2", Role::Reviewer, None, 7), 5, 1, "one");
        early_review.first_at = at(1);
        let groups = [
            reviewed(group("reviewer-1", Role::Reviewer, None, 9), 6, 1, "one"),
            built(
                group("web-worker", Role::TaskWorker, Some("web"), 70),
                1,
                "one",
            ),
            second,
            reviewed(group("reviewer-1", Role::Reviewer, None, 1), 4, 1, "one"),
            early_review,
        ];
        let report = task_report(&groups);
        assert_eq!(
            (
                report.build_micro_usd,
                report.review_micro_usd,
                report.turns
            ),
            (100, 17, 5)
        );
        assert_eq!(report.tokens, tokens(5));
        assert_eq!(report.workers[0].tokens, tokens(2));
        type Row<'a> = (&'a str, CostPart, u64, u64, Vec<String>, Option<&'a str>);
        let rows: Vec<Row> = report
            .workers
            .iter()
            .map(|row| {
                (
                    row.agent.as_str(),
                    row.part,
                    row.turns,
                    row.cost_micro_usd,
                    row.proposals.iter().map(ToString::to_string).collect(),
                    row.model.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("web-worker", CostPart::Build, 2, 100, vec![], Some("opus")),
                (
                    "reviewer-2",
                    CostPart::Review,
                    1,
                    7,
                    vec!["P-5".to_owned()],
                    Some("sonnet")
                ),
                (
                    "reviewer-1",
                    CostPart::Review,
                    2,
                    10,
                    vec!["P-4".to_owned(), "P-6".to_owned()],
                    Some("sonnet")
                ),
            ]
        );
        assert_eq!(task_report(&[]), TaskCostReport::default());
    }

    fn counts(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Tokens {
        Tokens {
            input,
            output,
            cache_read,
            cache_write,
        }
    }

    #[test]
    fn a_helper_is_measured_unavailable_or_not_applicable() {
        let reports = HelperReports {
            reports: 2,
            calls: 0,
            tokens: Some(Tokens::default()),
        };
        assert_eq!(
            HelperStatus::of(Some(reports), false),
            HelperStatus::Measured(reports),
            "a measurement wins over a launch that ruled the helper out"
        );
        assert_eq!(HelperStatus::of(None, true), HelperStatus::Unavailable);
        assert_eq!(HelperStatus::of(None, false), HelperStatus::NotApplicable);
        assert_eq!(HelperStatus::Measured(reports).measured(), Some(reports));
        assert_eq!(HelperStatus::NotApplicable.measured(), None);
        assert_eq!(HelperStatus::default(), HelperStatus::Unavailable);
    }

    #[test]
    fn helper_rows_add_up_only_when_every_row_has_tokens() {
        let opus = HelperModel {
            model: Some("claude-opus-5-5".to_owned()),
            calls: 2,
            tokens: Some(counts(31_201, 311, 0, 0)),
        };
        let unnamed = HelperModel {
            model: None,
            calls: 1,
            tokens: Some(counts(1, 2, 3, 4)),
        };
        assert_eq!(
            helper_total(&[opus.clone(), unnamed]),
            Some(HelperUsage {
                calls: 3,
                tokens: counts(31_202, 313, 3, 4),
            })
        );
        assert_eq!(helper_total(&[]), Some(HelperUsage::default()));
        let seen = HelperModel {
            model: Some("claude-haiku-5-5".to_owned()),
            calls: 4,
            tokens: None,
        };
        assert_eq!(helper_total(&[opus, seen]), None);
    }

    #[test]
    fn per_model_dollars_reconcile_within_their_rounding() {
        let row = |model: &str, cost: u64| TurnModel {
            model: model.to_owned(),
            cost_micro_usd: cost,
            tokens: Tokens::default(),
            thinking_tokens: None,
        };
        // The probe's advisor turn: $0.00384047 for the caller and $0.129536 for the advisor, $0.13337647 in all.
        let models = [
            row("claude-haiku-5-5", 3840),
            row("claude-opus-5-5", 129_536),
        ];
        assert!(models_reconcile(&models, 133_376));
        assert!(models_reconcile(&models, 133_378));
        assert!(!models_reconcile(&models, 133_379));
        assert!(!models_reconcile(&models, 0));
        assert!(!models_reconcile(&[], 0), "no rows is no split");
        assert!(models_reconcile(&[row("claude-haiku-5-5", 0)], 0));
        assert!(!models_reconcile(
            &[row("a", u64::MAX), row("b", 1)],
            u64::MAX
        ));
    }

    fn priced(model: &str, cost: u64) -> TurnModel {
        TurnModel {
            model: model.to_owned(),
            cost_micro_usd: cost,
            tokens: Tokens::default(),
            thinking_tokens: None,
        }
    }

    fn calls(model: Option<&str>, calls: u64) -> HelperModel {
        HelperModel {
            model: model.map(str::to_owned),
            calls,
            tokens: None,
        }
    }

    #[test]
    fn an_advisor_costs_its_own_model_only_when_no_other_caller_shares_it() {
        // The probe's advisor turn: the haiku caller and the opus advisor.
        let models = [
            priced("claude-haiku-5-5", 3840),
            priced("claude-opus-5-5", 129_536),
        ];
        let opus = [calls(Some("claude-opus-5-5"), 1)];
        let none = HelperRecord::ByModel(Vec::new());
        let haiku = Some("claude-haiku-5-5");
        assert_eq!(advisor_cost(&models, haiku, &opus, &none), Some(129_536));
        assert_eq!(
            advisor_cost(&models, haiku, &[], &HelperRecord::Unknown),
            Some(0)
        );
        assert_eq!(
            advisor_cost(&models, haiku, &[calls(Some("claude-opus-5-5"), 0)], &none),
            Some(0),
            "a turn without a call owes nothing"
        );
        assert_eq!(
            advisor_cost(&models, Some("claude-opus-5-5"), &opus, &none),
            None,
            "the caller's own model merges the advisor's dollars"
        );
        assert_eq!(advisor_cost(&models, None, &opus, &none), None);
        assert_eq!(advisor_cost(&[], haiku, &opus, &none), None, "no split");
        assert_eq!(
            advisor_cost(&models, haiku, &[calls(None, 1)], &none),
            None,
            "an unnamed advisor"
        );
        assert_eq!(
            advisor_cost(&models, haiku, &opus, &HelperRecord::Unknown),
            None,
            "an unknown subagent may share the advisor's model"
        );
        assert_eq!(
            advisor_cost(&models, haiku, &opus, &HelperRecord::Counted),
            None
        );
        let subagent = |model| HelperRecord::ByModel(vec![calls(model, 2)]);
        assert_eq!(
            advisor_cost(&models, haiku, &opus, &subagent(Some("claude-opus-5-5"))),
            None
        );
        assert_eq!(advisor_cost(&models, haiku, &opus, &subagent(None)), None);
        assert_eq!(
            advisor_cost(&models, haiku, &opus, &subagent(Some("claude-sonnet-5-5"))),
            Some(129_536)
        );
        assert_eq!(
            advisor_cost(&[priced("claude-haiku-5-5", 1)], haiku, &opus, &none),
            None,
            "the advisor's model has no row of its own"
        );
        // A caller named apart from its row: the opus row may hold the caller's dollars too.
        assert_eq!(
            advisor_cost(
                &[priced("claude-opus-5-5", 133_376)],
                Some("claude-opus-5-5[1m]"),
                &opus,
                &none
            ),
            None,
            "the caller has no row of its own"
        );
        // A subagent is a helper on the same rule, with the advisor as the other one.
        let advisor = HelperRecord::ByModel(opus.to_vec());
        assert_eq!(
            helper_cost(
                &models,
                haiku,
                &[calls(Some("claude-opus-5-5"), 3)],
                &advisor
            ),
            None
        );
    }

    fn turn(advisor: HelperRecord, subagent: HelperRecord, models: Vec<TurnModel>) -> TurnHelpers {
        TurnHelpers {
            interrupted: false,
            models,
            advisor,
            subagent,
        }
    }

    #[test]
    fn a_groups_helper_dollars_need_every_turn_and_its_models_need_every_name() {
        let haiku = Some("claude-haiku-5-5");
        let consulted = || {
            turn(
                HelperRecord::ByModel(vec![HelperModel {
                    model: Some("claude-opus-5-5".to_owned()),
                    calls: 1,
                    tokens: Some(counts(10, 1, 0, 0)),
                }]),
                HelperRecord::ByModel(Vec::new()),
                vec![
                    priced("claude-haiku-5-5", 4),
                    priced("claude-opus-5-5", 100),
                ],
            )
        };
        let quiet = turn(
            HelperRecord::ByModel(Vec::new()),
            HelperRecord::ByModel(vec![calls(Some("claude-sonnet-5-5"), 2)]),
            vec![
                priced("claude-haiku-5-5", 4),
                priced("claude-sonnet-5-5", 7),
            ],
        );
        let helpers = group_helpers(haiku, &[consulted(), consulted(), quiet.clone()]);
        assert_eq!(
            helpers.advisor,
            HelperBreakdown {
                models: Some(vec![HelperModel {
                    model: Some("claude-opus-5-5".to_owned()),
                    calls: 2,
                    tokens: Some(counts(20, 2, 0, 0)),
                }]),
                cost_micro_usd: Some(200),
            }
        );
        assert_eq!(
            helpers.subagent,
            HelperBreakdown {
                models: Some(vec![calls(Some("claude-sonnet-5-5"), 2)]),
                cost_micro_usd: Some(7),
            }
        );
        let mut interrupted = turn(HelperRecord::Unknown, HelperRecord::Unknown, Vec::new());
        interrupted.interrupted = true;
        assert_eq!(
            group_helpers(haiku, &[consulted(), interrupted])
                .advisor
                .cost_micro_usd,
            Some(100),
            "an interruption is no turn"
        );
        let unknown = turn(HelperRecord::Unknown, HelperRecord::Unknown, Vec::new());
        let partial = group_helpers(haiku, &[consulted(), unknown]);
        assert_eq!(
            partial.advisor.cost_micro_usd, None,
            "unknown stays unknown"
        );
        assert_eq!(partial.advisor.models.unwrap()[0].calls, 1);
        let counted = turn(HelperRecord::Counted, HelperRecord::Counted, Vec::new());
        assert_eq!(
            group_helpers(haiku, &[quiet, counted]).subagent,
            HelperBreakdown::default()
        );
        assert_eq!(group_helpers(haiku, &[]).advisor.cost_micro_usd, None);
    }

    fn owned(mut group: TurnGroup, goal: u32, version: u32, milestone: u32) -> TurnGroup {
        group.coverage.owner = Some((
            GoalId::from_number(goal).unwrap(),
            version,
            MilestoneId::from_number(milestone).unwrap(),
        ));
        group
    }

    fn phase(mut group: TurnGroup, phase: TurnPhase) -> TurnGroup {
        group.coverage.phase = phase;
        group
    }

    fn total_of(amounts: impl IntoIterator<Item = Amount>) -> (u64, Tokens, u64) {
        amounts.into_iter().fold(
            (0, Tokens::default(), 0),
            |(cost, tokens, turns), amount| {
                (
                    cost + amount.cost_micro_usd,
                    tokens.plus(amount.tokens),
                    turns + amount.turns,
                )
            },
        )
    }

    #[test]
    fn shared_work_stays_shared_even_with_an_owner_on_record() {
        let lead = phase(
            group("web-lead", Role::AreaLead, Some("web"), 5),
            TurnPhase::Shared,
        );
        let batch = owned(lead.clone(), 1, 1, 1);
        let built = owned(
            phase(
                built(group("w", Role::TaskWorker, Some("web"), 7), 1, "A"),
                TurnPhase::Build,
            ),
            1,
            2,
            3,
        );
        let old = phase(built.clone(), TurnPhase::Unknown);
        let old = TurnGroup {
            coverage: TurnCoverage {
                owner: None,
                ..old.coverage
            },
            ..old
        };
        let split = attribution(&[lead, batch, built, old]);
        assert_eq!(split.shared.cost_micro_usd, 10);
        assert_eq!(split.shared.workers, 1);
        assert_eq!(split.unattributed.cost_micro_usd, 7);
        assert_eq!(split.owned.len(), 1);
        let ((goal, version, milestone), amount) = split.owned[0];
        assert_eq!(
            (goal.to_string(), version, milestone.to_string()),
            ("G-1".to_owned(), 2, "MS-3".to_owned())
        );
        assert_eq!(amount.cost_micro_usd, 7);
    }

    fn arbitrary_group() -> impl proptest::strategy::Strategy<Value = TurnGroup> {
        use proptest::prelude::*;
        (
            0_u64..1_000_000,
            0_u64..50,
            0_u8..5,
            proptest::option::of((1_u32..4, 1_u32..3, 1_u32..4)),
            0_u8..3,
        )
            .prop_map(|(cost, turns, phase_index, owner, agent)| {
                let phases = [
                    TurnPhase::Build,
                    TurnPhase::Rework,
                    TurnPhase::Review,
                    TurnPhase::Shared,
                    TurnPhase::Unknown,
                ];
                let mut group = group(&format!("w-{agent}"), Role::TaskWorker, Some("web"), cost);
                group.turns = turns;
                group.tokens = tokens(turns);
                group.coverage.phase = phases[usize::from(phase_index)];
                match owner {
                    Some((goal, version, milestone)) => owned(group, goal, version, milestone),
                    None => group,
                }
            })
    }

    proptest::proptest! {
        #[test]
        fn owned_shared_and_unattributed_add_up_to_the_total(
            groups in proptest::collection::vec(arbitrary_group(), 0..24)
        ) {
            let total = report(&groups).total;
            let split = attribution(&groups);
            let parts = total_of(
                split.owned.iter().map(|(_, amount)| *amount)
                    .chain([split.shared, split.unattributed]),
            );
            proptest::prop_assert_eq!(parts, (total.cost_micro_usd, total.tokens, total.turns));
        }
    }

    proptest::proptest! {
        #[test]
        fn every_group_is_in_at_most_one_goal_and_the_goals_never_double_count(
            groups in proptest::collection::vec(
                (arbitrary_group(), proptest::option::of(1_u32..4), proptest::bool::ANY),
                0..24,
            )
        ) {
            let groups: Vec<TurnGroup> = groups
                .into_iter()
                .map(|(mut group, subject_goal, subject)| {
                    if subject {
                        group = built(group, 1, "A");
                    }
                    group.coverage.subject_goal = subject_goal.and_then(GoalId::from_number);
                    group
                })
                .collect();
            let goals: Vec<GoalId> = (1..4).filter_map(GoalId::from_number).collect();
            for group in &groups {
                let homes = goals.iter().filter(|goal| group.in_goal(**goal)).count();
                proptest::prop_assert!(homes <= 1);
            }
            let in_goals: u64 = goals
                .iter()
                .map(|goal| goal_report(*goal, &groups).total.cost_micro_usd)
                .sum();
            let outside: u64 = groups
                .iter()
                .filter(|group| goals.iter().all(|goal| !group.in_goal(*goal)))
                .map(|group| group.cost_micro_usd)
                .sum();
            proptest::prop_assert_eq!(in_goals + outside, report(&groups).total.cost_micro_usd);
        }
    }

    fn reworked(cause: Option<ReworkCause>, cost: u64) -> TurnGroup {
        let mut group = phase(
            built(group("w", Role::TaskWorker, Some("web"), cost), 1, "A"),
            TurnPhase::Rework,
        );
        group.coverage.rework_cause = cause;
        group.coverage.revision = ProposalId::from_number(3).map(|p| (p, 1));
        group.coverage.version.reviewer_fix_versions = 1;
        group
    }

    fn review_of(version: u32, conflict_only: bool, cost: u64) -> TurnGroup {
        let mut group = phase(
            reviewed(group("r", Role::Reviewer, None, cost), 3, 1, "A"),
            TurnPhase::Review,
        );
        group.coverage.revision = ProposalId::from_number(3).map(|p| (p, version));
        group.coverage.version = VersionFacts {
            conflict_only,
            reviewer_fix_versions: 1,
        };
        group
    }

    #[test]
    fn stored_rows_prove_a_failed_check_or_an_integration_conflict_and_leave_review_fixes_unclassified()
     {
        assert_eq!(
            reworked(Some(ReworkCause::Checks), 1).fix_class(),
            Some(FixClass::FailedCheck)
        );
        for cause in [ReworkCause::Changes, ReworkCause::Both] {
            assert_eq!(
                reworked(Some(cause), 1).fix_class(),
                Some(FixClass::ReviewRequested)
            );
        }
        assert_eq!(reworked(None, 1).fix_class(), None);
        assert_eq!(
            review_of(2, true, 1).fix_class(),
            Some(FixClass::IntegrationConflict)
        );
        assert_eq!(review_of(2, false, 1).fix_class(), None);
        assert_eq!(review_of(1, false, 1).fix_class(), None);
        let build = phase(
            built(group("w", Role::TaskWorker, Some("web"), 1), 1, "A"),
            TurnPhase::Build,
        );
        assert_eq!(build.fix_class(), None);
    }

    #[test]
    fn rework_and_review_splits_add_up_to_their_phase_totals() {
        let build = phase(
            built(group("w", Role::TaskWorker, Some("web"), 11), 1, "A"),
            TurnPhase::Build,
        );
        let other = phase(
            built(group("v", Role::TaskWorker, Some("web"), 13), 2, "B"),
            TurnPhase::Build,
        );
        let shared = phase(
            group("web-lead", Role::AreaLead, Some("web"), 17),
            TurnPhase::Shared,
        );
        let mut foreign = review_of(2, false, 19);
        foreign.coverage.revision = ProposalId::from_number(9).map(|p| (p, 2));
        let groups = vec![
            build,
            other,
            shared,
            reworked(Some(ReworkCause::Changes), 100),
            reworked(Some(ReworkCause::Checks), 200),
            reworked(Some(ReworkCause::Both), 300),
            reworked(None, 400),
            review_of(1, false, 1000),
            review_of(2, false, 2000),
            review_of(3, true, 3000),
            foreign,
        ];
        let rework = rework_report(&groups);
        assert_eq!(rework.build.cost_micro_usd, 24);
        assert_eq!(
            [
                rework.rework.changes,
                rework.rework.checks,
                rework.rework.both,
                rework.rework.unknown
            ]
            .map(|amount| amount.cost_micro_usd),
            [100, 200, 300, 400]
        );
        assert_eq!(
            [
                rework.review.initial,
                rework.review.revision,
                rework.review.conflict_only,
                rework.review.unknown
            ]
            .map(|amount| amount.cost_micro_usd),
            [1000, 2000, 3000, 19]
        );
        let by_phase = |wanted: TurnPhase| -> u64 {
            groups
                .iter()
                .filter(|g| g.coverage.phase == wanted)
                .map(|g| g.cost_micro_usd)
                .sum()
        };
        assert_eq!(rework.build.cost_micro_usd, by_phase(TurnPhase::Build));
        assert_eq!(rework.rework.total(), by_phase(TurnPhase::Rework));
        assert_eq!(rework.review.total(), by_phase(TurnPhase::Review));
        assert_eq!(rework.tasks.len(), 2);
        let a = &rework.tasks[0];
        assert_eq!(a.task.to_string(), "T-1", "the most rework first");
        assert_eq!(a.build.cost_micro_usd, 11);
        assert_eq!(
            a.proposals,
            ProposalId::from_number(3).into_iter().collect::<Vec<_>>()
        );
        assert_eq!(
            a.reviewer_fix_versions, 1,
            "a count of versions, not of turns"
        );
        assert_eq!(rework.reviewer_fix_versions, 1);
        assert_eq!(rework.tasks[1].rework.total(), 0);
    }

    #[test]
    fn a_goal_report_keeps_its_own_groups_and_its_tasks_without_an_owner() {
        let goal = GoalId::from_number(1).unwrap();
        let mine = owned(
            phase(
                built(group("w", Role::TaskWorker, Some("web"), 10), 1, "A"),
                TurnPhase::Build,
            ),
            1,
            2,
            1,
        );
        let rework = owned(reworked(Some(ReworkCause::Changes), 30), 1, 2, 1);
        let theirs = owned(
            phase(
                built(group("w", Role::TaskWorker, Some("web"), 50), 2, "B"),
                TurnPhase::Build,
            ),
            2,
            1,
            1,
        );
        let shared = phase(
            group("web-lead", Role::AreaLead, Some("web"), 70),
            TurnPhase::Shared,
        );
        let mut old = phase(
            built(group("w", Role::TaskWorker, Some("web"), 5), 4, "D"),
            TurnPhase::Unknown,
        );
        old.coverage.subject_goal = Some(goal);
        let mut elsewhere = old.clone();
        elsewhere.coverage.subject_goal = GoalId::from_number(2);
        let mut batch = owned(shared.clone(), 1, 2, 1);
        batch.subject = old.subject.clone();
        batch.coverage.subject_goal = Some(goal);
        let mut moved = theirs.clone();
        moved.coverage.subject_goal = Some(goal);
        let groups = [mine, rework, theirs, shared, old, elsewhere, batch, moved];
        let kept: Vec<&TurnGroup> = groups.iter().filter(|g| g.in_goal(goal)).collect();
        assert_eq!(
            kept.iter().map(|g| g.cost_micro_usd).collect::<Vec<_>>(),
            [10, 30, 5],
            "a batch with the goal on record, another goal's task and another goal's owner are not the goal's"
        );
        let report = goal_report(goal, &groups);
        assert_eq!(
            report.total.cost_micro_usd,
            kept.iter().map(|g| g.cost_micro_usd).sum::<u64>()
        );
        assert_eq!(report.owned_total.cost_micro_usd, 40);
        assert_eq!(
            report
                .owned
                .iter()
                .map(|((v, m, p), a)| (*v, m.to_string(), *p, a.cost_micro_usd))
                .collect::<Vec<_>>(),
            vec![
                (2, "MS-1".to_owned(), TurnPhase::Build, 10),
                (2, "MS-1".to_owned(), TurnPhase::Rework, 30)
            ]
        );
        assert_eq!(report.unattributed_total.cost_micro_usd, 5);
        assert_eq!(
            (
                report.total.cost_micro_usd,
                report.total.turns,
                report.total.workers
            ),
            (45, 3, 1),
            "the goal's total is its owned and unattributed parts, each worker once"
        );
        assert_eq!(report.unattributed[0].0.to_string(), "T-4");
        assert_eq!(report.rework.rework.changes.cost_micro_usd, 30);
        assert_eq!(
            report.rework.build.cost_micro_usd, 10,
            "unknown phase is no build"
        );
    }

    /// A session's total rises from $2.00 to $2.40, and the advisor's own model reports $0.10 of it: the turn is $0.40 with $0.10 of advisor, not $0.50.
    #[test]
    fn a_total_from_2_00_to_2_40_is_a_40_cent_turn_with_10_cents_of_advisor() {
        let (turn, total) = session_turn(2_400_000, 2_000_000);
        assert_eq!((turn, total), (400_000, 2_400_000));
        let priced = |model: &str, cost| TurnModel {
            model: model.to_owned(),
            cost_micro_usd: cost,
            tokens: Tokens::default(),
            thinking_tokens: None,
        };
        let models = [
            priced("claude-sonnet-5-5", 300_000),
            priced("claude-opus-5-5", 100_000),
        ];
        assert!(models_reconcile(&models, turn));
        assert!(
            !models_reconcile(&models, turn + 100_000),
            "adding the advisor again no longer matches the models"
        );
        let advisor = [HelperModel {
            model: Some("claude-opus-5-5".to_owned()),
            calls: 1,
            tokens: Some(Tokens::default()),
        }];
        assert_eq!(
            advisor_cost(
                &models,
                Some("claude-sonnet-5-5"),
                &advisor,
                &HelperRecord::ByModel(Vec::new())
            ),
            Some(100_000)
        );
        assert_eq!(
            advisor_cost(
                &[priced("claude-sonnet-5-5", 400_000)],
                Some("claude-sonnet-5-5"),
                &advisor,
                &HelperRecord::ByModel(Vec::new())
            ),
            None,
            "with only a total the split is not invented"
        );
    }
}
