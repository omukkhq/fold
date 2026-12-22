use fold_core::projects::notify::{NeedsYouNotice, short_title};

use crate::services::agents::{NeedsYouItem, NeedsYouKind};

/// The key that names `item` across reads of Needs you and across a daemon restart: its kind and the id, agent, target or [`NeedsYouItem::about`] it is about. The project folder's waiting item has its kind alone, as at most one waits, so it keeps its key while its paths change.
pub fn item_key(item: &NeedsYouItem) -> String {
    let kind = item.kind.as_str();
    let about = match item.kind {
        NeedsYouKind::Question => item.message.map(|(message, _)| message.to_string()),
        NeedsYouKind::Permission => item.question.map(|id| id.to_string()),
        NeedsYouKind::HumanReview => item.proposal.map(|id| id.to_string()),
        NeedsYouKind::RequestDraft => item.request.map(|id| id.to_string()),
        NeedsYouKind::KnowledgeRule => item.knowledge.map(|id| id.to_string()),
        NeedsYouKind::GoalApproval => item
            .goal
            .map(|goal| format!("{goal}:v{}", item.version.unwrap_or_default())),
        NeedsYouKind::GoalPaused => item
            .goal
            .map(|goal| format!("{goal}:{}", item.about.as_deref().unwrap_or_default())),
        NeedsYouKind::GoalCancelled => item.goal.map(|goal| goal.to_string()),
        NeedsYouKind::HumanTask | NeedsYouKind::Hold | NeedsYouKind::WorkerStalled => {
            item.task.map(|id| id.to_string())
        }
        NeedsYouKind::StaleClaim => item
            .proposal
            .map(|id| id.to_string())
            .or_else(|| item.task.map(|id| id.to_string())),
        NeedsYouKind::WorkerModelUnreachable if item.agent.is_none() => item.about.clone(),
        NeedsYouKind::WorkerUnreachable
        | NeedsYouKind::RuntimeMoveFailed
        | NeedsYouKind::WorkerModelUnreachable
        | NeedsYouKind::ClaudeNotFound
        | NeedsYouKind::ContextExhausted => item.agent.as_ref().map(ToString::to_string),
        NeedsYouKind::NotifyTargetOff => item.target.map(|id| id.to_string()),
        NeedsYouKind::HumanChange
        | NeedsYouKind::HeadMoved
        | NeedsYouKind::UnstashConflicted
        | NeedsYouKind::ChecksFileInvalidOnMain
        | NeedsYouKind::SetupPreflightFailed
        | NeedsYouKind::CleanupFailed
        | NeedsYouKind::AgentChange
        | NeedsYouKind::SharedChanged
        | NeedsYouKind::UsageLimit
        | NeedsYouKind::LoginRefused
        | NeedsYouKind::CostCap
        | NeedsYouKind::IntegrationBlocked => item.about.clone(),
        NeedsYouKind::FolderHeld => None,
    };
    match about {
        Some(about) => format!("{kind}:{about}"),
        None => kind.to_owned(),
    }
}

/// The public id a notice names for `item`: what its screen opens, the agent of an item about a worker, or the target of a target fold turned off.
fn public_id(item: &NeedsYouItem) -> Option<String> {
    match item.kind {
        NeedsYouKind::IntegrationBlocked => item.proposal.map(|id| id.to_string()),
        NeedsYouKind::GoalApproval | NeedsYouKind::GoalPaused | NeedsYouKind::GoalCancelled => {
            item.goal.map(|id| id.to_string())
        }
        NeedsYouKind::WorkerModelUnreachable if item.agent.is_none() => None,
        NeedsYouKind::HumanChange
        | NeedsYouKind::HeadMoved
        | NeedsYouKind::FolderHeld
        | NeedsYouKind::UnstashConflicted
        | NeedsYouKind::ChecksFileInvalidOnMain
        | NeedsYouKind::SetupPreflightFailed
        | NeedsYouKind::CleanupFailed
        | NeedsYouKind::AgentChange
        | NeedsYouKind::SharedChanged
        | NeedsYouKind::UsageLimit
        | NeedsYouKind::LoginRefused
        | NeedsYouKind::CostCap => None,
        _ => item_key(item).split_once(':').map(|(_, id)| id.to_owned()),
    }
}

/// The title of a notice: the proposal, request, task or target title, a question's short header, or words of fold's own. Never a message body, a hold's reason, a path, a commit or Claude Code's error text.
fn title(item: &NeedsYouItem) -> String {
    let agent = item
        .agent
        .as_ref()
        .map_or_else(|| "An agent".to_owned(), |agent| format!("@{agent}"));
    let own = |text: &Option<String>, fallback: &str| {
        text.as_deref()
            .map(short_title)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    let on_task = item
        .task
        .map_or_else(String::new, |task| format!(" on {task}"));
    // omp roles name the provider of their model; Claude Code keeps its own wording.
    let omp = (item.runtime == Some(fold_core::config::Runtime::Omp))
        .then(|| item.provider.as_deref().unwrap_or("the provider"));
    match item.kind {
        NeedsYouKind::Question => match &item.header {
            Some(header) if !short_title(header).is_empty() => short_title(header),
            _ if item.questions > 1 => {
                format!("{agent} asks {} questions{on_task}", item.questions)
            }
            _ => format!("{agent} asks a question{on_task}"),
        },
        NeedsYouKind::Permission => short_title(&format!(
            "{agent} asks to use {}",
            item.tool.as_deref().unwrap_or("a tool")
        )),
        NeedsYouKind::HumanReview => own(&item.title, "A proposal waits for your approval"),
        NeedsYouKind::RequestDraft => own(&item.title, "A card draft waits for you"),
        NeedsYouKind::HumanTask => own(&item.title, "A task is ready for a person"),
        NeedsYouKind::Hold => own(&item.title, "A task is on hold"),
        NeedsYouKind::KnowledgeRule => own(&item.title, "A proposed project rule waits for you"),
        NeedsYouKind::GoalApproval => format!(
            "{} v{} waits for your approval",
            goal_name(item),
            item.version.unwrap_or_default()
        ),
        NeedsYouKind::GoalPaused => format!("{} is paused", goal_name(item)),
        NeedsYouKind::GoalCancelled => {
            format!("{} is cancelled and has open work", goal_name(item))
        }
        NeedsYouKind::HumanChange => "Your change conflicts with main".to_owned(),
        NeedsYouKind::HeadMoved => "The project folder's Git branch moved".to_owned(),
        NeedsYouKind::FolderHeld => "The project folder waits on your changes".to_owned(),
        NeedsYouKind::UnstashConflicted => "An unstash left conflict markers".to_owned(),
        NeedsYouKind::ChecksFileInvalidOnMain => "The checks file on main is not valid".to_owned(),
        NeedsYouKind::SetupPreflightFailed => {
            "The setup of the checks file failed on main".to_owned()
        }
        NeedsYouKind::CleanupFailed => "A cleanup of the checks file failed".to_owned(),
        NeedsYouKind::WorkerUnreachable => format!("{agent} cannot reach fold"),
        NeedsYouKind::RuntimeMoveFailed => format!(
            "{agent} could not start on {}",
            item.runtime
                .map_or("its new runtime", |runtime| runtime.label())
        ),
        NeedsYouKind::WorkerModelUnreachable => match &item.agent {
            Some(_) => format!("{agent} cannot reach the model"),
            None if omp.is_some() => format!("fold cannot reach {}", omp.unwrap_or_default()),
            None => "fold cannot reach the model".to_owned(),
        },
        NeedsYouKind::ClaudeNotFound => {
            format!("{agent} cannot start: the daemon finds no claude")
        }
        NeedsYouKind::NotifyTargetOff => format!(
            "fold turned the notice target {} off",
            own(&item.title, "a target")
        ),
        NeedsYouKind::AgentChange => {
            format!("The project folder changed while {agent} worked")
        }
        NeedsYouKind::SharedChanged => format!("A shared file changed while {agent} worked"),
        NeedsYouKind::WorkerStalled => {
            format!("{}{on_task}", own(&item.title, &format!("{agent} stalled")))
        }
        NeedsYouKind::UsageLimit => format!(
            "{} reached its {}{}",
            omp.map_or_else(
                || "Claude Code".to_owned(),
                |provider| format!("omp on {provider}")
            ),
            item.limit.map_or("usage limit", |limit| limit.words()),
            if item.reset.is_none() && item.resets_at.is_none() {
                format!(" · {}", fold_core::recovery::RESET_UNKNOWN)
            } else {
                String::new()
            }
        ),
        NeedsYouKind::CostCap => format!(
            "{} stopped at a spend limit",
            omp.map_or_else(
                || "Claude Code".to_owned(),
                |provider| format!("omp on {provider}")
            )
        ),
        NeedsYouKind::ContextExhausted => {
            format!("The context of {agent} no longer fits its model")
        }
        NeedsYouKind::StaleClaim => format!("The claim of {agent}{on_task} went stale"),
        NeedsYouKind::LoginRefused if omp.is_some() => {
            let provider = omp.unwrap_or_default();
            match item.account.as_ref().filter(|name| !name.is_default()) {
                Some(name) => format!("{provider} refused the omp login of {name}"),
                None => format!("{provider} refused omp's own login"),
            }
        }
        NeedsYouKind::LoginRefused => {
            fold_core::turn_waits::login_refused_title(item.account.as_ref())
        }
        NeedsYouKind::IntegrationBlocked => match (item.batch, item.proposal) {
            (Some(batch), _) => format!("fold could not run the integration of {batch}"),
            (None, Some(proposal)) => format!("fold could not run the integration of {proposal}"),
            (None, None) => "fold could not run an integration".to_owned(),
        },
    }
}

fn goal_name(item: &NeedsYouItem) -> String {
    item.goal
        .map_or_else(|| "A goal".to_owned(), |goal| goal.to_string())
}

/// The path below the project in the web app of the screen that answers `item`, as the web app's Needs you list links it.
fn path(item: &NeedsYouItem) -> String {
    let id = |value: Option<String>| value.unwrap_or_default();
    match item.kind {
        NeedsYouKind::Question => match item.message {
            Some((_, thread)) => format!("messages?thread={thread}"),
            None => "messages".to_owned(),
        },
        NeedsYouKind::Permission => match item.question {
            Some(question) => format!("agents?question={question}"),
            None => "agents".to_owned(),
        },
        NeedsYouKind::HumanReview | NeedsYouKind::IntegrationBlocked => {
            format!("proposals/{}", id(item.proposal.map(|p| p.to_string())))
        }
        NeedsYouKind::RequestDraft => {
            format!("requests/{}", id(item.request.map(|r| r.to_string())))
        }
        NeedsYouKind::HumanTask
        | NeedsYouKind::Hold
        | NeedsYouKind::WorkerStalled
        | NeedsYouKind::StaleClaim => {
            format!("t/{}", id(item.task.map(|t| t.to_string())))
        }
        NeedsYouKind::HumanChange
        | NeedsYouKind::HeadMoved
        | NeedsYouKind::FolderHeld
        | NeedsYouKind::UnstashConflicted
        | NeedsYouKind::ChecksFileInvalidOnMain
        | NeedsYouKind::SetupPreflightFailed
        | NeedsYouKind::CleanupFailed
        | NeedsYouKind::AgentChange
        | NeedsYouKind::SharedChanged => "repository".to_owned(),
        NeedsYouKind::WorkerUnreachable
        | NeedsYouKind::RuntimeMoveFailed
        | NeedsYouKind::WorkerModelUnreachable
        | NeedsYouKind::ClaudeNotFound
        | NeedsYouKind::UsageLimit
        | NeedsYouKind::LoginRefused
        | NeedsYouKind::CostCap
        | NeedsYouKind::ContextExhausted => "agents".to_owned(),
        NeedsYouKind::NotifyTargetOff => "settings".to_owned(),
        NeedsYouKind::KnowledgeRule => "knowledge".to_owned(),
        NeedsYouKind::GoalApproval => format!(
            "goals/{}?version={}",
            id(item.goal.map(|g| g.to_string())),
            item.version.unwrap_or_default()
        ),
        NeedsYouKind::GoalPaused | NeedsYouKind::GoalCancelled => {
            format!("goals/{}", id(item.goal.map(|g| g.to_string())))
        }
    }
}

/// `item` as a notice names it.
pub fn notice_item(item: &NeedsYouItem) -> NeedsYouNotice {
    NeedsYouNotice {
        kind: item.kind.as_str().to_owned(),
        item: public_id(item),
        title: title(item),
        humans: item
            .humans
            .iter()
            .chain(item.human.iter())
            .map(ToString::to_string)
            .collect(),
        path: path(item),
    }
}

#[cfg(test)]
mod tests {
    use fold_core::{
        AgentName, MessageId, NotifyTargetId, PermissionQuestionId, ProposalId, TaskId, Timestamp,
    };

    use super::*;

    fn of(kind: NeedsYouKind) -> NeedsYouItem {
        NeedsYouItem::new(kind, Timestamp::from_millis(7).unwrap())
    }

    #[test]
    fn a_question_names_its_message_and_never_its_body() {
        let mut item = of(NeedsYouKind::Question);
        item.message = Some((
            MessageId::from_number(31).unwrap(),
            MessageId::from_number(30).unwrap(),
        ));
        item.agent = Some(AgentName::parse("backend").unwrap());
        item.task = TaskId::from_number(18);
        assert_eq!(item_key(&item), "question:m-31");
        let notice = notice_item(&item);
        assert_eq!(notice.item.as_deref(), Some("m-31"));
        assert_eq!(notice.title, "@backend asks a question on T-18");
        assert_eq!(notice.path, "messages?thread=m-30");
        item.header = Some("Chart\nlibrary".to_owned());
        assert_eq!(notice_item(&item).title, "Chart library");
    }

    #[test]
    fn a_refused_login_names_its_harness_and_its_account() {
        use fold_core::accounts::AccountName;
        use fold_core::config::Runtime;

        let refused = |runtime, account: &str| {
            let mut item = of(NeedsYouKind::LoginRefused);
            item.runtime = Some(runtime);
            item.provider = Some("anthropic".to_owned());
            item.account = Some(AccountName::parse(account).unwrap());
            notice_item(&item).title
        };
        assert_eq!(
            refused(Runtime::Claude, "work"),
            "The Claude Code login of work was refused"
        );
        assert_eq!(
            refused(Runtime::Claude, "default"),
            "Claude Code's login was refused"
        );
        assert_eq!(
            refused(Runtime::Omp, "work"),
            "anthropic refused the omp login of work"
        );
        assert_eq!(
            refused(Runtime::Omp, "default"),
            "anthropic refused omp's own login"
        );
    }

    #[test]
    fn limits_and_stops_name_their_cause_and_never_the_runtimes_text() {
        use fold_core::accounts::AccountName;
        use fold_core::config::Runtime;

        let error = "You've hit your monthly spend limit · secret detail";
        let mut limit = of(NeedsYouKind::UsageLimit);
        limit.runtime = Some(Runtime::Omp);
        limit.provider = Some("openai-codex".to_owned());
        limit.about = Some("omp:openai-codex:".to_owned());
        limit.title = Some(error.to_owned());
        let shown = notice_item(&limit);
        assert_eq!(
            shown.title,
            "omp on openai-codex reached its usage limit · Reset time unknown"
        );
        assert_eq!(shown.item, None);
        limit.resets_at = Some(Timestamp::from_millis(90).unwrap());
        assert_eq!(
            notice_item(&limit).title,
            "omp on openai-codex reached its usage limit"
        );

        let capped = |runtime, provider: &str, account: &str| {
            let mut item = of(NeedsYouKind::CostCap);
            item.runtime = Some(runtime);
            item.provider = Some(provider.to_owned());
            item.account = Some(AccountName::parse(account).unwrap());
            item.about = Some(format!("{}:{provider}:{account}", runtime.as_str()));
            item.title = Some(error.to_owned());
            item
        };
        let claude = capped(Runtime::Claude, "anthropic", "work-a");
        assert_eq!(item_key(&claude), "cost_cap:claude:anthropic:work-a");
        let shown = notice_item(&claude);
        assert_eq!(shown.title, "Claude Code stopped at a spend limit");
        assert_eq!((shown.item, shown.path.as_str()), (None, "agents"));
        assert_ne!(
            item_key(&claude),
            item_key(&capped(Runtime::Claude, "anthropic", "work-b")),
            "each account has its own item"
        );
        assert_eq!(
            notice_item(&capped(Runtime::Omp, "openai-codex", "work-a")).title,
            "omp on openai-codex stopped at a spend limit"
        );

        let mut full = of(NeedsYouKind::ContextExhausted);
        full.agent = Some(AgentName::parse("review").unwrap());
        full.title = Some("Prompt is too long".to_owned());
        assert_eq!(item_key(&full), "context_exhausted:review");
        let shown = notice_item(&full);
        assert_eq!(
            shown.title,
            "The context of @review no longer fits its model"
        );
        assert_eq!(shown.item.as_deref(), Some("review"));
    }

    #[test]
    fn every_kind_has_a_key_a_title_and_a_path() {
        let mut review = of(NeedsYouKind::HumanReview);
        review.proposal = ProposalId::from_number(3);
        review.title = Some("Database schema".to_owned());
        review.human = fold_core::HumanName::parse("ana").ok();
        let shown = notice_item(&review);
        assert_eq!(
            (shown.item.as_deref(), shown.title.as_str()),
            (Some("P-3"), "Database schema")
        );
        assert_eq!(
            (shown.path.as_str(), shown.humans.as_slice()),
            ("proposals/P-3", ["ana".to_owned()].as_slice())
        );

        let mut rule = of(NeedsYouKind::KnowledgeRule);
        rule.knowledge = "K-3".parse().ok();
        rule.title = Some("Keep the cache at 80k".to_owned());
        assert_eq!(item_key(&rule), "knowledge_rule:K-3");
        let shown = notice_item(&rule);
        assert_eq!(
            (
                shown.item.as_deref(),
                shown.title.as_str(),
                shown.path.as_str()
            ),
            (Some("K-3"), "Keep the cache at 80k", "knowledge")
        );

        let mut approval = of(NeedsYouKind::GoalApproval);
        approval.goal = "G-2".parse().ok();
        approval.version = Some(3);
        approval.title = Some("Reports load in a second".to_owned());
        assert_eq!(item_key(&approval), "goal_approval:G-2:v3");
        let shown = notice_item(&approval);
        assert_eq!(
            (
                shown.item.as_deref(),
                shown.title.as_str(),
                shown.path.as_str()
            ),
            (
                Some("G-2"),
                "G-2 v3 waits for your approval",
                "goals/G-2?version=3"
            )
        );
        let mut paused = of(NeedsYouKind::GoalPaused);
        paused.goal = "G-2".parse().ok();
        paused.version = Some(2);
        paused.about = Some("1700".to_owned());
        paused.reason = Some("a reason a person wrote".to_owned());
        assert_eq!(item_key(&paused), "goal_paused:G-2:1700");
        let shown = notice_item(&paused);
        assert_eq!(
            (shown.title.as_str(), shown.path.as_str()),
            ("G-2 is paused", "goals/G-2")
        );
        let mut cancelled = of(NeedsYouKind::GoalCancelled);
        cancelled.goal = "G-2".parse().ok();
        assert_eq!(item_key(&cancelled), "goal_cancelled:G-2");
        assert_eq!(
            notice_item(&cancelled).title,
            "G-2 is cancelled and has open work"
        );

        let mut hold = of(NeedsYouKind::Hold);
        hold.task = TaskId::from_number(12);
        hold.title = Some("Ship it".to_owned());
        hold.reason = Some("a reason a human wrote".to_owned());
        assert_eq!(item_key(&hold), "blocker:T-12");
        assert_eq!(notice_item(&hold).title, "Ship it");

        let mut permission = of(NeedsYouKind::Permission);
        permission.question = PermissionQuestionId::from_number(2);
        permission.tool = Some("Bash".to_owned());
        permission.title = Some("curl -H 'Authorization: secret' example.com".to_owned());
        let shown = notice_item(&permission);
        assert_eq!(
            shown.title, "An agent asks to use Bash",
            "the call stays out of a notice"
        );
        assert_eq!(shown.path, "agents?question=pq-2");

        let mut worker = of(NeedsYouKind::WorkerModelUnreachable);
        worker.agent = Some(AgentName::parse("api-lead").unwrap());
        worker.title = Some("Claude Code's own error text".to_owned());
        assert_eq!(item_key(&worker), "worker_model_unreachable:api-lead");
        assert_eq!(
            notice_item(&worker).title,
            "@api-lead cannot reach the model"
        );

        let stalled = NeedsYouItem::worker_stalled(
            AgentName::parse("web-worker").unwrap(),
            TaskId::from_number(12),
            crate::live::LiveActivity {
                state: crate::live::ActivityState::Silent,
                call: None,
                slot: None,
                since: Timestamp::from_millis(9).unwrap(),
                supervised: true,
                told: vec!["web-lead".to_owned()],
                parked_by: None,
                wait_for: None,
            },
            Timestamp::from_millis(9 + 12 * 60_000).unwrap(),
        );
        assert_eq!(item_key(&stalled), "worker_stalled:T-12");
        let shown = notice_item(&stalled);
        assert_eq!(
            shown.title,
            "No activity from @web-worker for 12 min on T-12"
        );
        let mut untitled = stalled.clone();
        untitled.title = None;
        assert_eq!(notice_item(&untitled).title, "@web-worker stalled on T-12");
        assert_eq!(shown.path, "t/T-12");
        assert_eq!(
            stalled.reason.as_deref(),
            Some("restart it in a new session: `fld worker restart web-worker`")
        );

        let off = NeedsYouItem::notify_target_off(
            Timestamp::EPOCH,
            NotifyTargetId::from_number(4).unwrap(),
            "Release bot",
            "check the URL",
        );
        assert_eq!(item_key(&off), "notify_target_off:nt-4");
        let shown = notice_item(&off);
        assert_eq!(shown.item.as_deref(), Some("nt-4"));
        assert_eq!(shown.path, "settings");
        assert!(shown.title.contains("Release bot"));

        let blocked =
            NeedsYouItem::integration_blocked(crate::services::reviews::BlockedIntegration {
                proposal: ProposalId::from_number(61).unwrap(),
                task: TaskId::from_number(9).unwrap(),
                version: 4,
                title: "Migrate the schema".to_owned(),
                batch: None,
                blocked: crate::services::reviews::BlockedRun {
                    run: fold_core::CheckRunId::from_number(12).unwrap(),
                    reason: crate::services::reviews::BlockedReason::CheckDirSetup,
                    since: Timestamp::from_millis(40).unwrap(),
                },
            });
        assert_eq!(item_key(&blocked), "integration_blocked:cr-12");
        let shown = notice_item(&blocked);
        assert_eq!(shown.item.as_deref(), Some("P-61"));
        assert_eq!(shown.title, "fold could not run the integration of P-61");
        assert_eq!(shown.path, "proposals/P-61");
        let mut of_batch = blocked.clone();
        of_batch.batch = Some(fold_core::ReviewBatchId::from_number(3).unwrap());
        assert_eq!(item_key(&of_batch), "integration_blocked:cr-12");
        assert_eq!(
            notice_item(&of_batch).title,
            "fold could not run the integration of rb-3"
        );

        let mut change = of(NeedsYouKind::HumanChange);
        change.paths = vec!["secret/path.rs".to_owned()];
        change.about = Some("tree-1".to_owned());
        assert_eq!(item_key(&change), "human_change:tree-1");
        assert_eq!(notice_item(&change).item, None);

        let moved = |since: i64, hint: &str| {
            item_key(&NeedsYouItem::head_moved(
                Timestamp::from_millis(since).unwrap(),
                hint.to_owned(),
            ))
        };
        assert_eq!(
            moved(5, "run `git switch main`"),
            moved(90, "run `git switch main`")
        );
        assert_ne!(
            moved(5, "run `git switch main`"),
            moved(5, "run `git reset --soft 1a2b`")
        );
        let held = |paths: &[&str]| {
            item_key(&NeedsYouItem::folder_held(
                Timestamp::from_millis(3).unwrap(),
                paths.iter().map(|path| (*path).to_owned()).collect(),
            ))
        };
        assert_eq!(held(&["a.txt"]), held(&["a.txt", "b.txt"]));
        assert_eq!(held(&["a.txt"]), "folder_held");

        for kind in [
            NeedsYouKind::Question,
            NeedsYouKind::Permission,
            NeedsYouKind::HumanReview,
            NeedsYouKind::RequestDraft,
            NeedsYouKind::HumanTask,
            NeedsYouKind::Hold,
            NeedsYouKind::HumanChange,
            NeedsYouKind::HeadMoved,
            NeedsYouKind::FolderHeld,
            NeedsYouKind::UnstashConflicted,
            NeedsYouKind::ChecksFileInvalidOnMain,
            NeedsYouKind::SetupPreflightFailed,
            NeedsYouKind::CleanupFailed,
            NeedsYouKind::WorkerUnreachable,
            NeedsYouKind::WorkerModelUnreachable,
            NeedsYouKind::ClaudeNotFound,
            NeedsYouKind::NotifyTargetOff,
            NeedsYouKind::IntegrationBlocked,
        ] {
            let item = notice_item(&of(kind));
            assert!(!item.title.is_empty(), "{kind:?}");
            assert!(!item.path.is_empty(), "{kind:?}");
            assert_eq!(item.kind, kind.as_str());
        }
    }
}
