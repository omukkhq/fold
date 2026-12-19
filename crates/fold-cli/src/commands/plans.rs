use std::io::Write;
use std::num::NonZeroU32;
use std::path::Path;

use clap::{Args, Subcommand};
use fold_daemon::http::candidates::{
    EscalationView, ExposureView, PlanCandidatePage, PlanCandidateSummary, PlanCandidateView,
    PlanDecisionAction, PlanKindView, PlanOperationView, PlanReviewAction, PlanRouteView,
    PlanScopeView,
};
use fold_daemon::services::tasks::{FrozenTask, MAX_PLAN_NAME_CHARS};
use serde_json::json;

use super::goals::Options;
use super::remote::RemoteError;
use crate::output::{self, Item, escape_control};

#[derive(Args, Debug)]
pub struct PlanArgs {
    #[command(subcommand)]
    command: PlanCommand,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand, Debug)]
enum PlanCommand {
    /// List the latest version of each plan in plan name order
    List {
        /// Show only plans awaiting a decision
        #[arg(long)]
        pending_only: bool,
        /// Continue after this plan name
        #[arg(long, value_name = "NAME", value_parser = plan_name)]
        after: Option<String>,
        /// Number of plans per page, capped at 100
        #[arg(long, value_name = "N", default_value = "25")]
        limit: NonZeroU32,
    },
    /// Inspect the frozen tasks and any decision on this version
    Show(ExactPlan),
    /// Approve this version and publish its tasks together
    Approve(ExactPlan),
    /// Return this version to the main agent without publishing any tasks
    Return {
        #[command(flatten)]
        plan: ExactPlan,
        /// Explain what the next version should change
        #[arg(long)]
        reason: String,
    },
}

#[derive(Args, Debug)]
struct ExactPlan {
    /// The plan name from fld plan list
    #[arg(value_parser = plan_name)]
    name: String,
    /// The exact version to inspect or decide
    #[arg(long, value_name = "N")]
    version: NonZeroU32,
}

// A plan name is both a URL path segment and a possible pagination cursor.
fn plan_name(name: &str) -> Result<String, &'static str> {
    valid_name(name)
        .then(|| name.to_owned())
        .ok_or("use 1 to 80 ASCII letters, digits, hyphens or underscores")
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_PLAN_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl ExactPlan {
    fn path(&self) -> String {
        format!("main/plans/{}/versions/{}", self.name, self.version)
    }
}

impl PlanArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match &self.command {
            PlanCommand::List {
                pending_only,
                after,
                limit,
            } => {
                let mut path = format!("main/plans?pending_only={pending_only}&limit={limit}");
                if let Some(after) = after {
                    path.push_str("&after=");
                    path.push_str(after);
                }
                self.options
                    .request(&path, None, out, |page: PlanCandidatePage| {
                        let mut lines = Vec::new();
                        for plan in page.plans {
                            lines.push(headline(&plan));
                            let name = plan.name;
                            if !valid_name(&name) {
                                return Err(RemoteError::Answer);
                            }
                            let show = if name.starts_with('-') {
                                let command = self.options.with_paths(format!(
                                    "fld plan show --version {}",
                                    plan.version
                                ));
                                format!("{command} -- {name}")
                            } else {
                                self.options.with_paths(format!(
                                    "fld plan show {name} --version {}",
                                    plan.version
                                ))
                            };
                            lines.push(format!("  {show}"));
                        }
                        if lines.is_empty() {
                            lines.push("No plans on this page".to_owned());
                        }
                        if let Some(next) = page.next {
                            if !valid_name(&next) {
                                return Err(RemoteError::Answer);
                            }
                            let filter = if *pending_only { " --pending-only" } else { "" };
                            let join = if next.starts_with('-') { "=" } else { " " };
                            lines.push(self.options.with_paths(format!(
                                "more: fld plan list{filter} --after{join}{next} --limit {limit}"
                            )));
                        }
                        Ok(lines)
                    })
            }
            PlanCommand::Show(plan) => self.options.request(&plan.path(), None, out, plan_lines),
            PlanCommand::Approve(plan) => {
                self.decide(plan, PlanReviewAction::ApproveAndPublish, None, out)
            }
            PlanCommand::Return { plan, reason } => {
                self.decide(plan, PlanReviewAction::RequestChanges, Some(reason), out)
            }
        }
    }

    fn decide(
        &self,
        plan: &ExactPlan,
        action: PlanReviewAction,
        reason: Option<&str>,
        out: &mut impl Write,
    ) -> Result<(), RemoteError> {
        self.options.request(
            &format!("{}/decision", plan.path()),
            Some(&json!({"action": action, "reason": reason})),
            out,
            plan_lines,
        )
    }
}

fn headline(plan: &PlanCandidateSummary) -> String {
    let state = match plan.decision.as_ref().map(|d| d.action) {
        Some(PlanDecisionAction::ApproveAndPublish) => "approved and published",
        Some(PlanDecisionAction::RequestChanges) => "changes requested",
        Some(PlanDecisionAction::TerminalConsent) => "published with terminal consent",
        Some(PlanDecisionAction::Delegated) => "published under the goal's delegation",
        None if plan.version != plan.latest_version => "superseded",
        None => "awaiting approval",
    };
    format!(
        "{} v{}  {state}  {}",
        escape_control(&plan.name),
        plan.version,
        escape_control(&plan.summary)
    )
}

pub(super) fn plan_lines(view: PlanCandidateView) -> Result<Vec<String>, RemoteError> {
    let plan = view.summary;
    let mut item = Item::new(headline(&plan));
    item.detail(format_args!(
        "by {} · {}",
        output::person(&escape_control(&plan.author)),
        output::local_time(plan.created_at)
    ));
    if plan.version != plan.latest_version {
        item.detail(format_args!(
            "read-only; latest version: {}",
            plan.latest_version
        ));
    }
    if let Some(scope) = &plan.scope {
        item.detail(format_args!(
            "{} v{} · {} · based on plan revision {}",
            scope.goal, scope.goal_version, scope.milestone, scope.expected_plan_revision
        ));
        item.detail(format_args!(
            "{} · route: {}",
            kind_name(plan.kind),
            route_name(plan.route, scope)
        ));
    }
    if let Some(reason) = &plan.reason {
        item.detail(format_args!("why: {}", escape_control(reason)));
    }
    if !plan.criteria.is_empty() {
        item.detail(format_args!(
            "serves: {}",
            escape_control(&plan.criteria.join(", "))
        ));
    }
    for (position, operation) in plan.operations.iter().enumerate() {
        item.detail(format_args!(
            "{}. {}",
            position + 1,
            operation_line(operation)
        ));
    }
    if let Some(exposure) = exposure_line(&plan.exposure) {
        item.detail(exposure);
    }
    for escalation in &view.escalations {
        item.detail(format_args!(
            "beyond the delegation: {}",
            escalation_line(escalation)
        ));
    }
    if let Some(draft) = plan.source_draft {
        item.detail(format_args!("from draft: {}", escape_control(&draft)));
    }
    if let Some(thread) = plan.thread {
        item.detail(format_args!("thread: {thread}"));
    }
    if plan.review_all {
        item.detail("project requires human review of all proposal tasks");
    }
    if let Some(decision) = plan.decision {
        let who = match decision.action {
            PlanDecisionAction::TerminalConsent => "terminal consent recorded by",
            PlanDecisionAction::Delegated => "published under the delegation by",
            _ => "decision by",
        };
        item.detail(format_args!(
            "{who} {} · {}",
            output::person(&escape_control(&decision.actor)),
            output::local_time(decision.at)
        ));
        if let Some(reason) = decision.reason {
            item.detail(format_args!("reason: {}", escape_control(&reason)));
        }
        for task in decision.tasks {
            item.detail(format_args!("{} → {}", escape_control(&task.key), task.id));
        }
    }
    let mut items = Vec::with_capacity(view.tasks.len() + 1);
    items.push(item);
    items.extend(
        view.tasks
            .iter()
            .map(|task| task_item(task, plan.review_all)),
    );
    Ok(output::items(items))
}

fn kind_name(kind: PlanKindView) -> &'static str {
    match kind {
        PlanKindView::Plan => "plan",
        PlanKindView::Amendment => "amendment",
        PlanKindView::Adoption => "adoption",
    }
}

fn route_name(route: PlanRouteView, scope: &PlanScopeView) -> String {
    match route {
        PlanRouteView::Delegated => {
            format!("delegated under {} v{}", scope.goal, scope.goal_version)
        }
        PlanRouteView::Human => "a person decides".to_owned(),
        PlanRouteView::Terminal => "the user's words in the terminal".to_owned(),
    }
}

fn operation_line(operation: &PlanOperationView) -> String {
    match operation {
        PlanOperationView::Split { task, into } => {
            format!("split {task} into {}", escape_control(&into.join(", ")))
        }
        PlanOperationView::Order { task, after } => format!("order {task} after {after}"),
        PlanOperationView::AddPrerequisite { task, needs } => {
            format!("{task} needs {}", escape_control(needs))
        }
        PlanOperationView::Retry {
            task,
            criterion,
            evidence,
            feature,
        } => {
            let failure = match (criterion, evidence, feature) {
                (Some(criterion), Some(evidence), _) => {
                    format!("evidence {evidence} of {}", escape_control(criterion))
                }
                (_, _, Some(feature)) => format!("the flow test of {feature}"),
                _ => "a failure".to_owned(),
            };
            format!("retry {failure} with {}", escape_control(task))
        }
        PlanOperationView::Adopt { task } => format!("adopt {task}"),
    }
}

/// What a revision brings in beyond the project's own work, which a person who decides it must be able to authorize; `None` when it brings in nothing.
pub(super) fn exposure_line(exposure: &ExposureView) -> Option<String> {
    let mut parts = Vec::new();
    for (name, values) in [
        ("providers", &exposure.providers),
        ("payers", &exposure.payers),
        ("external resources", &exposure.external_resources),
    ] {
        if !values.is_empty() {
            parts.push(format!("{name} {}", escape_control(&values.join(", "))));
        }
    }
    if let Some(spend) = exposure.spend_micro_usd {
        parts.push(format!("spending {}", super::goals::dollars(spend)));
    }
    (!parts.is_empty()).then(|| format!("brings in: {}", parts.join(" · ")))
}

fn escalation_line(escalation: &EscalationView) -> String {
    let mut line = escape_control(&escalation.reason);
    if let Some(position) = escalation.operation {
        line.push_str(&format!(" (operation {position})"));
    }
    if let Some(task) = &escalation.task {
        line.push_str(&format!(" ({})", escape_control(task)));
    }
    line
}

fn task_item(task: &FrozenTask, review_all: bool) -> Item {
    let mut item = Item::new(format!(
        "{} ({})  {}",
        escape_control(&task.key),
        escape_control(&task.kind),
        escape_control(&task.title)
    ));
    if !task.description.is_empty() {
        item.detail(escape_control(&task.description));
    }
    for (field, values) in [("labels", &task.labels), ("needs", &task.needs)] {
        if !values.is_empty() {
            item.detail(format_args!(
                "{field}: {}",
                escape_control(&values.join(", "))
            ));
        }
    }
    for (field, value) in [
        ("area", &task.area),
        ("parent", &task.parent),
        ("model", &task.model),
        ("hold", &task.hold),
        ("human review", &task.review_reason),
        ("reviewer", &task.reviewer),
    ] {
        if let Some(value) = value {
            item.detail(format_args!("{field}: {}", escape_control(value)));
        }
    }
    if task.feature {
        item.detail("feature parent");
    }
    if task.main_approves {
        item.detail("main self-approval requested");
    }
    if task.review_reason.is_none() {
        if review_all && task.kind == "proposal" {
            item.detail("human review required by project");
        } else if !task.main_approves && task.labels.iter().any(|label| label == "main") {
            item.detail("human review required for Main");
        }
    }
    for step in &task.checklist {
        let list = step.checklist.as_deref().unwrap_or("checklist");
        item.detail(format_args!(
            "{}: {}",
            escape_control(list),
            escape_control(&step.text)
        ));
    }
    item
}
