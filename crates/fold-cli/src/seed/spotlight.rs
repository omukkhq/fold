use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Args;
use fold_cli::daemon_client::{ClientConfig, DaemonClient};
use fold_core::ProjectPaths;
use fold_daemon::services::agents::DEV_STUB_DIR;
use hyper::Method;
use serde_json::{Value, json};

use super::agent::Agent;
use super::scripts::{
    call, insert, one_part, one_turn, proposal_of, reviewer, start, workspace, write,
};
use super::stub::script::Script;
use super::{
    DevDaemon, HUMAN, SeedError, all_proposals, blocking, create_project, no_failed_worker, route,
};
use crate::output;
use crate::serve::{self, Dirs};

/// The project settings of the fixture: enough worker places that the build runs many stub workers at once, and models no Claude Code knows, as the demo has them.
const CONFIG: &str = "
[integration]
automatic = true

[workers]
task_worker = 16
reviewer = 32

[roles.area_lead]
model = \"fold-dev-stub\"
advisor = \"fold-dev-stub\"

[roles.review_lead]
model = \"fold-dev-stub\"
advisor = \"fold-dev-stub\"

[roles.task_worker]
model = \"fold-dev-stub\"
advisor = \"fold-dev-stub\"

[roles.reviewer]
model = \"fold-dev-stub\"
advisor = \"fold-dev-stub\"
";

/// One check that always passes, for proposals and integrations, so every proposal and integration runs its checks as on a real project.
const CHECKS_FILE: &str = "fold-checks.toml";
const CHECKS: &str =
    "[[check]]\nname = \"pass\"\nrun = \"true\"\nstage = [\"proposal\", \"integration\"]\n";

/// The areas of the fixture; the tasks go to them in turn. Each area's name is also its label.
const AREAS: [&str; 4] = ["api", "web", "core", "docs"];
const REVIEW_LEAD: &str = "review-lead";

/// The edits of each task worker, each with its checkpoint, and the line comments of each reviewer. With the check runs they bring the events near the measured project's 66 for each task.
const EDITS: usize = 20;
const COMMENTS: usize = 3;
// Every commented line exists: the file has its first line and one for each edit.
const _: () = assert!(COMMENTS <= EDITS + 1);

/// Between two reads of the build's progress.
const POLL: Duration = Duration::from_secs(2);
/// The build fails when the proposals do not change for this long.
const STUCK: Duration = Duration::from_secs(300);
/// How many event types the build's output names with their counts.
const TOP_EVENT_TYPES: usize = 12;
/// The most events one `get_events` call returns.
const EVENT_PAGE: u32 = 500;

#[derive(Args, Debug)]
pub struct SpotlightArgs {
    /// The project directory; it must not exist
    #[arg(long)]
    dir: PathBuf,
    /// Unix socket of the running daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Divide every count of the fixture by this, such as 100 for a run of seconds
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    divide: u32,
}

/// How many tasks the fixture has, and what happens to them. The tasks with a proposal come first; the proposals of the last `unreviewed` of them get no reviewer, and every `marked_every`-th of the others has the human review mark, so its approved proposal waits for a human. Every other proposal is approved and integrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub tasks: usize,
    pub proposals: usize,
    pub marked: usize,
    pub unreviewed: usize,
}

/// What the build does with one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// A task worker proposes, a reviewer approves and fold integrates.
    Integrated,
    /// As `Integrated`, but the task has the human review mark, so the approved proposal stays open for the human.
    Marked,
    /// A task worker proposes, and the proposal waits for a reviewer.
    Unreviewed,
    /// Nobody works on the task.
    Idle,
}

impl Shape {
    /// The size of the largest real project measured: about 3,500 ended workers and agents, 2,000 tasks and 1,800 proposals.
    pub const FULL: Shape = Shape {
        tasks: 2_000,
        proposals: 1_800,
        marked: 90,
        unreviewed: 40,
    };

    /// Every count divided by `divide`, and at least 1.
    pub fn divided(divide: u32) -> Shape {
        let divide = usize::try_from(divide).unwrap_or(usize::MAX).max(1);
        let part = |count: usize| (count / divide).max(1);
        Shape {
            tasks: part(Self::FULL.tasks),
            proposals: part(Self::FULL.proposals),
            marked: part(Self::FULL.marked),
            unreviewed: part(Self::FULL.unreviewed),
        }
    }

    fn reviewed(&self) -> usize {
        self.proposals.saturating_sub(self.unreviewed)
    }

    fn marked_every(&self) -> usize {
        (self.reviewed() / self.marked.max(1)).max(1)
    }

    fn fate(&self, index: usize) -> Fate {
        if index >= self.proposals {
            Fate::Idle
        } else if index >= self.reviewed() {
            Fate::Unreviewed
        } else if (index + 1).is_multiple_of(self.marked_every()) {
            Fate::Marked
        } else {
            Fate::Integrated
        }
    }
}

pub fn run(args: &SpotlightArgs, dirs: &Dirs, out: &mut impl Write) -> Result<(), SeedError> {
    let dir = std::path::absolute(&args.dir)?;
    if dir.exists() {
        return Err(SeedError::Exists { dir });
    }
    let started = Instant::now();
    let runtime = serve::current_thread_runtime().map_err(SeedError::Runtime)?;
    let daemon = runtime.block_on(DevDaemon::probe(args.socket.as_deref(), dirs))?;
    let (slug, root) = create_project(
        &dir,
        "Spotlight",
        false,
        &daemon.socket,
        CONFIG,
        &[(CHECKS_FILE, CHECKS)],
        dirs,
    )?;
    let shape = Shape::divided(args.divide);
    let counts = runtime.block_on(build(&daemon, &root, &slug, shape))?;

    let mut write = |text: String| output::line(out, &text).map_err(SeedError::Write);
    write(format!("built project {slug} at {}", root.display()))?;
    write(format!(
        "build_seconds: {:.0}",
        started.elapsed().as_secs_f64()
    ))?;
    for (name, count) in counts {
        write(format!("{name}: {count}"))?;
    }
    Ok(())
}

/// One task of the fixture: its id, number, area and fate.
struct Planned {
    id: String,
    number: String,
    area: &'static str,
    fate: Fate,
}

async fn build(
    daemon: &DevDaemon,
    root: &Path,
    slug: &str,
    shape: Shape,
) -> Result<Vec<(String, u64)>, SeedError> {
    let human = DaemonClient::new(
        ClientConfig::running(daemon.socket.clone()),
        Some(HUMAN.to_owned()),
    );
    let main = Agent::connect(daemon, root, "main", &["main"]).await?;
    let outcome = async {
        let tasks = plan(&main, &human, slug, shape).await?;
        write_scripts(root, &tasks).await?;
        main.call(
            "start_worker",
            json!({"role": "review_lead", "name": REVIEW_LEAD}),
        )
        .await?;
        for area in AREAS {
            main.call(
                "start_worker",
                json!({"role": "area_lead", "name": lead(area), "area": area}),
            )
            .await?;
        }
        settle(&main, &human, root, slug, shape).await?;
        counts(&main, &human, slug).await
    }
    .await;
    main.close().await;
    outcome
}

fn lead(area: &str) -> String {
    format!("{area}-lead")
}

/// The labels and areas, and every task. The human adds one task first, which makes them known to the project, so a task can name them as its human reviewer.
async fn plan(
    main: &Agent,
    human: &DaemonClient,
    slug: &str,
    shape: Shape,
) -> Result<Vec<Planned>, SeedError> {
    route(
        human,
        slug,
        Method::POST,
        "/tasks",
        Some(json!({"title": "Plan the next release", "description": "Pick the work of the next release."})),
    )
    .await?;
    for area in AREAS {
        main.call("create_label", json!({"name": area, "color": "slate"}))
            .await?;
        main.call("define_area", json!({"name": area, "label": area}))
            .await?;
    }
    let mut tasks = Vec::with_capacity(shape.tasks);
    for index in 0..shape.tasks {
        let area = AREAS[index % AREAS.len()];
        let made = main
            .call(
                "create_task",
                json!({
                    "title": format!("Add the {area} change {index}"),
                    "description": format!("Change {index} of the {area} area."),
                    "labels": [area],
                }),
            )
            .await?;
        let id = made["id"]
            .as_str()
            .ok_or(SeedError::Unexpected {
                tool: "create_task",
            })?
            .to_owned();
        let fate = shape.fate(index);
        if fate == Fate::Marked {
            main.call(
                "require_human_review",
                json!({"task": id, "reviewer": HUMAN, "reason": "The change touches the release."}),
            )
            .await?;
        }
        tasks.push(Planned {
            number: id.trim_start_matches("T-").to_owned(),
            id,
            area,
            fate,
        });
    }
    Ok(tasks)
}

fn worker(task: &Planned) -> String {
    format!("work-{}", task.number)
}

fn reviewer_of(task: &Planned) -> String {
    format!("review-{}", task.number)
}

/// Every script, by agent name: a lead per area that starts the task worker of each of its tasks with a proposal, a review lead that starts a reviewer for each proposal to review as soon as it exists, and the task workers and reviewers.
fn scripts(tasks: &[Planned]) -> Vec<(String, Script)> {
    let mut scripts = Vec::new();
    for area in AREAS {
        let starts = tasks
            .iter()
            .filter(|task| task.area == area && task.fate != Fate::Idle)
            .map(|task| start("task_worker", &worker(task), ("tasks", &task.id)))
            .collect();
        scripts.push((lead(area), one_turn(starts, "Started the task workers.")));
    }
    let mut review_steps = Vec::new();
    for task in tasks
        .iter()
        .filter(|task| matches!(task.fate, Fate::Integrated | Fate::Marked))
    {
        let saved = format!("p{}", task.number);
        review_steps.push(proposal_of(&task.id, &saved));
        review_steps.push(start(
            "reviewer",
            &reviewer_of(task),
            ("proposals", &format!("${{{saved}}}")),
        ));
        scripts.push((reviewer_of(task), review_script(task)));
    }
    scripts.push((
        REVIEW_LEAD.to_owned(),
        one_turn(review_steps, "Started the reviewers."),
    ));
    for task in tasks.iter().filter(|task| task.fate != Fate::Idle) {
        scripts.push((worker(task), work_script(task)));
    }
    scripts
}

fn change_path(task: &Planned) -> String {
    format!("{}/change-{}.txt", task.area, task.number)
}

/// A task worker reports to its lead as it starts, halfway and at the end, and records a checkpoint after each edit, as a real worker's history has them. The proposal checks run before the proposal exists, so `create_proposal` answers without an id: fold opens the proposal once they pass and tells the worker.
fn work_script(task: &Planned) -> Script {
    let path = change_path(task);
    let title = format!("Add change {}", task.number);
    let tell = |body: String| {
        call(
            "send_message",
            json!({"to": [lead(task.area)], "body": body, "task": task.id}),
        )
    };
    let mut steps = vec![
        workspace(&task.id),
        tell(format!("Starting {}.", task.id)),
        write(&path, &format!("Change {}.\n", task.number)),
    ];
    for line in 1..=EDITS {
        steps.push(insert(&path, line, &format!("Line {line}.\n")));
        steps.push(call("record_checkpoint", json!({"ws": "${ws}"})));
        if line == EDITS / 2 {
            steps.push(tell(format!("{} is half done.", task.id)));
        }
    }
    steps.extend([
        call("record_changes", json!({"ws": "${ws}", "message": title})),
        call(
            "create_proposal",
            json!({
                "task": task.id,
                "title": title,
                "intent": one_part("Adds one file.", "Change", "Adds the change file.", &[&path]),
                "evidence": "The pass check runs.",
            }),
        ),
        tell(format!("Sent the proposal of {}; its checks run.", task.id)),
    ]);
    one_turn(steps, "Sent the proposal.")
}

/// A reviewer approves with a comment on each of the first lines of the change, then tells the review lead.
fn review_script(task: &Planned) -> Script {
    let path = change_path(task);
    let comments: Vec<Value> = (1..=COMMENTS)
        .map(|line| {
            json!({
                "path": path,
                "start_line": line,
                "end_line": line,
                "side": "new",
                "body": format!("Line {line} reads well."),
            })
        })
        .collect();
    let mut script = reviewer(
        &task.id,
        json!({"verdict": "approve", "body": "Reads well.", "comments": comments}),
    );
    if let Some(turn) = script.turns.first_mut() {
        turn.steps.push(call(
            "send_message",
            json!({"to": [REVIEW_LEAD], "body": "Approved ${proposal}.", "task": task.id}),
        ));
    }
    script
}

async fn write_scripts(root: &Path, tasks: &[Planned]) -> Result<(), SeedError> {
    let dir = ProjectPaths::new(root).fold_dir().join(DEV_STUB_DIR);
    let files: Vec<(PathBuf, Vec<u8>)> = scripts(tasks)
        .into_iter()
        .map(|(agent, script)| {
            let text = serde_json::to_vec(&script).map_err(std::io::Error::other)?;
            Ok((dir.join(format!("{agent}.json")), text))
        })
        .collect::<std::io::Result<_>>()?;
    blocking(move || {
        for (path, text) in files {
            std::fs::write(path, text)?;
        }
        Ok(())
    })
    .await
}

/// The proposals as the build sees them: how many exist, how many are still open, and how many of those an agent approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Progress {
    total: usize,
    open: usize,
    approved_open: usize,
}

impl Progress {
    fn of(listed: &[Value]) -> Progress {
        let open: Vec<&Value> = listed
            .iter()
            .filter(|proposal| proposal["state"] == "open")
            .collect();
        Progress {
            total: listed.len(),
            open: open.len(),
            approved_open: open
                .iter()
                .filter(|proposal| proposal["latest_verdict"] == "approve")
                .count(),
        }
    }

    /// Every task with work has its proposal, every reviewed proposal without the mark is integrated, and every marked one has its agent approval.
    fn done(&self, tasks: &[Fate]) -> bool {
        let count = |fate: Fate| tasks.iter().filter(|task| **task == fate).count();
        let marked = count(Fate::Marked);
        self.total == count(Fate::Integrated) + marked + count(Fate::Unreviewed)
            && self.open == marked + count(Fate::Unreviewed)
            && self.approved_open == marked
    }
}

/// Waits until the proposals reach their fates and every worker but the leads has stopped, then stops the leads too. A reviewer stays idle after its verdict and holds its place until its idle time ends, so the main agent stops each one whose turn has ended, as a lead frees places for the waiting starts.
async fn settle(
    main: &Agent,
    human: &DaemonClient,
    root: &Path,
    slug: &str,
    shape: Shape,
) -> Result<(), SeedError> {
    let fates: Vec<Fate> = (0..shape.tasks).map(|index| shape.fate(index)).collect();
    let mut last = None;
    let mut changed = Instant::now();
    loop {
        no_failed_worker(main, root).await?;
        stop_reviewers(main).await?;
        let progress = Progress::of(&all_proposals(human, slug).await?);
        if progress.done(&fates) && only_idle_leads(main).await? {
            break;
        }
        if last != Some(progress) {
            last = Some(progress);
            changed = Instant::now();
        } else if changed.elapsed() > STUCK {
            return Err(SeedError::Timeout {
                what: "the proposals' end states",
            });
        }
        tokio::time::sleep(POLL).await;
    }
    for name in AREAS
        .iter()
        .map(|area| lead(area))
        .chain([REVIEW_LEAD.to_owned()])
    {
        main.call("stop_worker", json!({"name": name})).await?;
    }
    let deadline = Instant::now() + STUCK;
    while !running(main).await?.is_empty() {
        if Instant::now() > deadline {
            return Err(SeedError::Timeout {
                what: "the stop of the leads",
            });
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

/// The workers whose process has not stopped.
async fn running(main: &Agent) -> Result<Vec<Value>, SeedError> {
    let workers = main.call("list_workers", json!({})).await?;
    Ok(workers["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|worker| worker["state"] != "stopped")
        .cloned()
        .collect())
}

/// Stops every reviewer that waits idle after its turn.
async fn stop_reviewers(main: &Agent) -> Result<(), SeedError> {
    for worker in running(main).await? {
        let Some(name) = worker["name"].as_str() else {
            continue;
        };
        if name.starts_with("review-") && name != REVIEW_LEAD && super::done(&worker) {
            main.call("stop_worker", json!({"name": name})).await?;
        }
    }
    Ok(())
}

/// Only the leads run, and each waits idle after its turn.
async fn only_idle_leads(main: &Agent) -> Result<bool, SeedError> {
    let leads: Vec<String> = AREAS
        .iter()
        .map(|area| lead(area))
        .chain([REVIEW_LEAD.to_owned()])
        .collect();
    Ok(running(main).await?.iter().all(|worker| {
        worker["state"] == "idle"
            && worker["name"]
                .as_str()
                .is_some_and(|name| leads.iter().any(|lead| lead == name))
    }))
}

/// The counts of the built project, as its routes and tools give them.
async fn counts(
    main: &Agent,
    human: &DaemonClient,
    slug: &str,
) -> Result<Vec<(String, u64)>, SeedError> {
    let length = |value: &Value| value.as_array().map_or(0, |items| items.len() as u64);
    // The routes of the screens hold only the unstopped workers and the last few that stopped, so the whole history comes through the tools.
    let workers = main
        .call("list_workers", json!({"include_stopped": true}))
        .await?;
    let agents = main.call("list_agents", json!({})).await?;
    let board = route(human, slug, Method::GET, "/board", None).await?;
    let listed = all_proposals(human, slug).await?;
    let with_mark = listed
        .iter()
        .filter(|proposal| !proposal["human_review"].is_null())
        .count() as u64;
    let open = listed
        .iter()
        .filter(|proposal| proposal["state"] == "open")
        .count() as u64;
    let tasks = board["columns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|column| column["total"].as_u64())
        .sum();
    let mut counts = [
        ("workers", length(&workers["workers"])),
        ("agents", length(&agents["agents"])),
        ("tasks", tasks),
        ("proposals", listed.len() as u64),
        ("proposals_open", open),
        ("proposals_with_human_review_mark", with_mark),
        (
            "proposals_without_human_review_mark",
            listed.len() as u64 - with_mark,
        ),
    ]
    .into_iter()
    .map(|(name, count)| (name.to_owned(), count))
    .collect::<Vec<_>>();
    let by_type = events(main).await?;
    counts.push(("events".to_owned(), by_type.values().sum()));
    counts.extend(
        top_types(&by_type)
            .into_iter()
            .map(|(kind, count)| (format!("events_{}", kind.replace('.', "_")), count)),
    );
    Ok(counts)
}

/// The `TOP_EVENT_TYPES` most frequent event types, most frequent first, a tie in name order.
fn top_types(by_type: &BTreeMap<String, u64>) -> Vec<(&str, u64)> {
    let mut types: Vec<(&str, u64)> = by_type
        .iter()
        .map(|(kind, count)| (kind.as_str(), *count))
        .collect();
    types.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(right.0)));
    types.truncate(TOP_EVENT_TYPES);
    types
}

/// How many events of each type the project has, read page by page.
async fn events(main: &Agent) -> Result<BTreeMap<String, u64>, SeedError> {
    let mut after = 0;
    let mut by_type = BTreeMap::new();
    loop {
        let page = main
            .call("get_events", json!({"after": after, "limit": EVENT_PAGE}))
            .await?;
        let read = page["events"].as_array().map_or(&[][..], Vec::as_slice);
        if read.is_empty() {
            return Ok(by_type);
        }
        for event in read {
            let kind = event["type"]
                .as_str()
                .ok_or(SeedError::Unexpected { tool: "get_events" })?;
            *by_type.entry(kind.to_owned()).or_insert(0) += 1;
        }
        after = page["next"]
            .as_u64()
            .ok_or(SeedError::Unexpected { tool: "get_events" })?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seed::stub::script::Step;

    fn count(shape: Shape, fate: Fate) -> usize {
        (0..shape.tasks)
            .filter(|index| shape.fate(*index) == fate)
            .count()
    }

    #[test]
    fn the_full_shape_has_the_measured_proportions() {
        let shape = Shape::FULL;
        assert_eq!(count(shape, Fate::Idle), 200);
        assert_eq!(count(shape, Fate::Unreviewed), 40);
        let marked = count(shape, Fate::Marked);
        assert!((90..=100).contains(&marked), "{marked}");
        assert_eq!(count(shape, Fate::Integrated), 1_760 - marked);
    }

    #[test]
    fn a_divided_shape_keeps_one_of_each_fate() {
        let shape = Shape::divided(100);
        assert_eq!(
            shape,
            Shape {
                tasks: 20,
                proposals: 18,
                marked: 1,
                unreviewed: 1
            }
        );
        for fate in [Fate::Integrated, Fate::Marked, Fate::Unreviewed, Fate::Idle] {
            assert!(count(shape, fate) >= 1, "{fate:?}");
        }
        assert_eq!(Shape::divided(1), Shape::FULL);
        assert_eq!(Shape::divided(u32::MAX).tasks, 1);
    }

    #[test]
    fn every_task_with_work_has_a_worker_script_and_each_reviewed_one_a_reviewer() {
        let shape = Shape::divided(100);
        let tasks: Vec<Planned> = (0..shape.tasks)
            .map(|index| Planned {
                id: format!("T-{}", index + 2),
                number: (index + 2).to_string(),
                area: AREAS[index % AREAS.len()],
                fate: shape.fate(index),
            })
            .collect();
        let names: Vec<String> = scripts(&tasks).into_iter().map(|(name, _)| name).collect();
        let workers = names
            .iter()
            .filter(|name| name.starts_with("work-"))
            .count();
        let reviewers = names
            .iter()
            .filter(|name| name.starts_with("review-") && *name != REVIEW_LEAD)
            .count();
        assert_eq!(workers, shape.proposals);
        assert_eq!(reviewers, shape.proposals - shape.unreviewed);
        assert!(names.iter().any(|name| name == "api-lead"));
        assert!(names.iter().any(|name| name == REVIEW_LEAD));
    }

    fn calls(script: &Script, tool: &str) -> Vec<Value> {
        script
            .turns
            .iter()
            .flat_map(|turn| &turn.steps)
            .filter_map(|step| match step {
                Step::Call(call) if call.tool == tool => {
                    Some(Value::Object(call.arguments.clone()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_task_worker_checkpoints_each_edit_and_reports_to_its_lead() {
        let task = Planned {
            id: "T-7".to_owned(),
            number: "7".to_owned(),
            area: "web",
            fate: Fate::Integrated,
        };
        let script = work_script(&task);
        assert_eq!(calls(&script, "record_checkpoint").len(), EDITS);
        let messages = calls(&script, "send_message");
        assert_eq!(messages.len(), 3);
        assert!(
            messages
                .iter()
                .all(|message| message["to"] == json!(["web-lead"]))
        );
        assert_eq!(calls(&script, "create_proposal")[0]["task"], "T-7");

        let review = review_script(&task);
        let comments = &calls(&review, "submit_review")[0]["comments"];
        assert_eq!(comments.as_array().map(Vec::len), Some(COMMENTS));
        assert_eq!(comments[0]["path"], "web/change-7.txt");
        assert_eq!(
            calls(&review, "send_message")[0]["to"],
            json!([REVIEW_LEAD])
        );
    }

    #[test]
    fn the_top_event_types_come_most_frequent_first_and_ties_by_name() {
        let mut by_type: BTreeMap<String, u64> = (0..20)
            .map(|index| (format!("type.{index:02}"), 1))
            .collect();
        by_type.insert("task.created".to_owned(), 9);
        by_type.insert("message.sent".to_owned(), 9);
        let top = top_types(&by_type);
        assert_eq!(top.len(), TOP_EVENT_TYPES);
        assert_eq!(top[0], ("message.sent", 9));
        assert_eq!(top[1], ("task.created", 9));
        assert_eq!(top[2], ("type.00", 1));
        assert!(top_types(&BTreeMap::new()).is_empty());
    }

    #[test]
    fn the_build_is_done_only_when_every_proposal_has_its_end_state() {
        let fates = [Fate::Integrated, Fate::Marked, Fate::Unreviewed, Fate::Idle];
        let proposal =
            |state: &str, verdict: Value| json!({"state": state, "latest_verdict": verdict});
        let done = [
            proposal("integrated", json!("approve")),
            proposal("open", json!("approve")),
            proposal("open", Value::Null),
        ];
        assert!(Progress::of(&done).done(&fates));
        let waiting = [
            proposal("open", json!("approve")),
            proposal("open", json!("approve")),
            proposal("open", Value::Null),
        ];
        assert!(!Progress::of(&waiting).done(&fates));
        let missing = [proposal("integrated", json!("approve"))];
        assert!(!Progress::of(&missing).done(&fates));
        assert!(!Progress::of(&[]).done(&fates));
    }

    #[tokio::test]
    async fn the_build_is_done_only_with_the_ended_proposals_of_every_page() {
        let fates = [Fate::Integrated, Fate::Integrated, Fate::Marked];
        let proposal =
            |state: &str, verdict: Value| json!({"state": state, "latest_verdict": verdict});
        let first = json!({
            "proposals": [proposal("open", json!("approve")), proposal("integrated", json!("approve"))],
            "next_cursor": "P-2",
        });
        let older = json!({"proposals": [proposal("integrated", json!("approve"))]});
        let listed = crate::seed::read_pages(|cursor| {
            let page = if cursor.is_some() {
                older.clone()
            } else {
                first.clone()
            };
            async move { Ok(page) }
        })
        .await
        .unwrap();
        assert!(Progress::of(&listed).done(&fates));
        let first_page = first["proposals"].as_array().unwrap();
        assert!(!Progress::of(first_page).done(&fates));
    }

    #[test]
    fn the_fixture_settings_are_a_valid_project_configuration() {
        let config = fold_core::ProjectConfig::from_toml(CONFIG).unwrap();
        assert_eq!(config.workers.limits().task_worker, 16);
        fold_core::reviews::checks::ChecksFile::parse(CHECKS).unwrap();
    }
}
