use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use chrono::{DateTime, Days, LocalResult, NaiveDate, TimeZone};
use clap::{Args, ValueEnum};
use fold_cli::daemon_client::Response;
use fold_core::{GoalId, TaskId, Timestamp};
use hyper::Method;
use serde_json::Value;

use super::remote::{RemoteError, refusal, request_host, request_project};
use crate::output;

const HOUR_MILLIS: i64 = 60 * 60 * 1000;

/// How many tasks the summary lists.
const TOP_TASKS: usize = 10;

/// `fld cost` counts its days in the terminal's time zone, as the web app counts them in the viewer's.
const DAYS_NOTE: &str = "Today and the last 7 days start at midnight in your time zone.";

/// The cost view's note: the main agent's session is outside fold's view, and fold guesses no number for it. A project whose `[main] supervised` setting is on has fold run the main agent as a worker, so its cost is in the numbers and the note is left out.
const MAIN_NOTE: &str = "The main agent runs in your own Claude Code session or omp window, which fold does not supervise, so its cost is not in these numbers.";

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    Role,
    Area,
    Model,
    Worker,
    Task,
    Goal,
    Milestone,
    Phase,
    Runtime,
    Account,
    Advisor,
}

#[derive(Args, Debug)]
pub struct CostArgs {
    /// Count only the turns since a time: today, 12h, 7d, a local date such as 2026-10-01, or an RFC 3339 time; days start at local midnight
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    /// Print one split in full instead of the summary: role, area, model, worker, task, goal, milestone, phase, runtime, account (the login that ran the turns) or advisor (the advisor calls that stored turns made; fold gives no worker an advisor)
    #[arg(long, value_enum, value_name = "SPLIT")]
    by: Option<Split>,
    /// Print what one task cost, per worker that built or reviewed it, such as T-12
    #[arg(long, value_name = "TASK", conflicts_with_all = ["since", "by"])]
    task: Option<String>,
    /// Print what the work on one goal cost, by goal version, milestone and phase, such as G-7
    #[arg(long, value_name = "GOAL", conflicts_with_all = ["since", "by", "task"])]
    goal: Option<String>,
    /// Print the advisor by caller model, as --by advisor does
    #[arg(long, conflicts_with_all = ["by", "task", "goal"])]
    advisors: bool,
    /// Print by role the context of each turn's first and largest request, and the cache reads and writes of the role's turns with the writes by cache lifetime
    #[arg(long, conflicts_with_all = ["by", "task", "goal", "advisors", "json"])]
    context: bool,
    /// Print what each project of this host that you may read cost: all time, today and the last 7 days
    #[arg(long, conflicts_with_all = ["since", "by", "task", "goal", "advisors", "context", "project"])]
    projects: bool,
    /// Print what each connection, a host account's login of one runtime and provider, ran across the projects of this daemon, with each project's share; --since narrows it
    #[arg(long, conflicts_with_all = ["by", "task", "goal", "project", "advisors", "context", "projects"])]
    connections: bool,
    /// Print the daemon's answer as JSON
    #[arg(long)]
    json: bool,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

fn now() -> Timestamp {
    Timestamp::from_system_time(SystemTime::now()).unwrap_or(Timestamp::EPOCH)
}

/// The date that holds `at` in `zone`.
fn local_date<Zone: TimeZone>(at: Timestamp, zone: &Zone) -> Option<NaiveDate> {
    DateTime::from_timestamp_millis(at.as_millis())
        .map(|time| time.with_timezone(zone).date_naive())
}

/// The first instant of `date` in `zone`: its midnight, the earlier one when a clock change repeats it, or the first minute after the gap when a clock change skips it.
fn day_start<Zone: TimeZone>(date: NaiveDate, zone: &Zone) -> Option<Timestamp> {
    (0..24 * 60).find_map(|minute| {
        let local = date.and_hms_opt(minute / 60, minute % 60, 0)?;
        // `chrono::Local` gives a repeated time with its later instant first, so `earliest` would take the second midnight.
        let start = match zone.from_local_datetime(&local) {
            LocalResult::Single(start) => start,
            LocalResult::Ambiguous(one, other) => one.min(other),
            LocalResult::None => return None,
        };
        Timestamp::from_millis(start.timestamp_millis()).ok()
    })
}

/// The first instant in `zone` of the day `days` days before the one that holds `now`.
fn days_ago<Zone: TimeZone>(now: Timestamp, days: u64, zone: &Zone) -> Option<Timestamp> {
    let date = local_date(now, zone)?.checked_sub_days(Days::new(days))?;
    day_start(date, zone)
}

/// The start of `--since` in `zone`: `today` is local midnight, `Nd` local midnight of the day N-1 days ago so `7d` is the last 7 days as the web app counts them, `Nh` N hours ago, a date its local midnight, and an RFC 3339 time itself.
fn since<Zone: TimeZone>(
    text: &str,
    now: Timestamp,
    zone: &Zone,
) -> Result<Timestamp, RemoteError> {
    let invalid = || {
        RemoteError::Fold(
            fold_core::FoldError::new(
                fold_core::codes::INVALID_REQUEST,
                format!(
                    "--since {} is not a time fld reads",
                    output::escape_control(text)
                ),
            )
            .with_hint("pass today, 12h, 7d, a date such as 2026-10-01 or an RFC 3339 time"),
        )
    };
    if text == "today" {
        return days_ago(now, 0, zone).ok_or_else(invalid);
    }
    let count = |suffix: char| {
        text.strip_suffix(suffix)
            .and_then(|digits| digits.parse::<u32>().ok())
            .filter(|count| (1..=100_000).contains(count))
    };
    if let Some(days) = count('d') {
        return days_ago(now, u64::from(days - 1), zone).ok_or_else(invalid);
    }
    if let Some(hours) = count('h') {
        return Timestamp::from_millis(
            now.as_millis()
                .saturating_sub(i64::from(hours) * HOUR_MILLIS),
        )
        .map_err(|_| invalid());
    }
    if text.len() == 10 {
        return NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .and_then(|date| day_start(date, zone))
            .ok_or_else(invalid);
    }
    Timestamp::parse_rfc3339(text).map_err(|_| invalid())
}

/// Prints the project's cost, or one task's, as `fld cost` describes it, starting the daemon when none runs.
pub fn run_cost(args: &CostArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    let ask = |action: &str| {
        request_project(
            args.socket.as_deref(),
            args.project.as_deref(),
            Method::GET,
            action,
        )
    };
    let by = if args.advisors {
        Some(Split::Advisor)
    } else {
        args.by
    };
    let lines = if args.projects {
        let now = now();
        let day = days_ago(now, 0, &chrono::Local).unwrap_or(now);
        let week = days_ago(now, 6, &chrono::Local).unwrap_or(now);
        let response = request_host(
            args.socket.as_deref(),
            Method::GET,
            &format!(
                "/api/v1/projects?today={}&week={}",
                day.as_millis(),
                week.as_millis()
            ),
        )?;
        if args.json {
            json_lines(&response)?
        } else {
            projects_lines(&response)?
        }
    } else if args.connections {
        let query = match &args.since {
            Some(text) => format!("?since={}", since(text, now(), &chrono::Local)?.as_millis()),
            None => String::new(),
        };
        let response = request_host(
            args.socket.as_deref(),
            Method::GET,
            &format!("/api/v1/connections/usage{query}"),
        )?;
        if args.json {
            json_lines(&response)?
        } else {
            connection_lines(&response)?
        }
    } else if args.context {
        let range = match &args.since {
            Some(text) => Some(since(text, now(), &chrono::Local)?),
            None => None,
        };
        let cost = match range {
            Some(start) => ask(&format!("cost?since={}", start.as_millis()))?,
            None => ask("cost")?,
        };
        context_lines(&cost, range, &output::local_time)?
    } else if let Some(goal) = &args.goal {
        let goal: GoalId = goal.parse().map_err(fold_core::FoldError::from)?;
        let response = ask(&format!("goals/{goal}/cost"))?;
        if args.json {
            json_lines(&response)?
        } else {
            // A shared project's socket refuses the progress route to its members, which leaves the criteria unavailable, not the cost.
            let progress = ask(&format!("goals/{goal}/progress")).unwrap_or(Response {
                status: 0,
                body: Value::Null,
            });
            goal_lines(&response, &progress, &output::local_time)?
        }
    } else if let Some(task) = &args.task {
        let task: TaskId = task.parse().map_err(fold_core::FoldError::from)?;
        let response = ask(&format!("cost/tasks/{task}"))?;
        if args.json {
            json_lines(&response)?
        } else {
            task_lines(&response, main_supervised(&ask("workers")?)?)?
        }
    } else {
        let now = now();
        match &args.since {
            Some(text) => {
                let start = since(text, now, &chrono::Local)?;
                let response = ask(&format!("cost?since={}", start.as_millis()))?;
                if args.json {
                    json_lines(&response)?
                } else {
                    range_lines(
                        &response,
                        start,
                        by,
                        main_supervised(&ask("workers")?)?,
                        &output::local_time,
                    )?
                }
            }
            None => {
                let all = ask("cost")?;
                if args.json {
                    json_lines(&all)?
                } else {
                    let range = |days| {
                        let start = days_ago(now, days, &chrono::Local).unwrap_or(now);
                        ask(&format!("cost?since={}", start.as_millis()))
                    };
                    let day = range(0)?;
                    let week = range(6)?;
                    summary_lines(
                        &all,
                        &day,
                        &week,
                        by,
                        main_supervised(&ask("workers")?)?,
                        &output::local_time,
                    )?
                }
            }
        }
    };
    for line in lines {
        output::line(out, &line)?;
    }
    Ok(())
}

/// What `fld cost --connections` prints: each connection with its total, then each project's share, the most expensive first; then the projects whose turns are not counted.
fn connection_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let body = &response.body;
    let mut lines = vec!["BY CONNECTION".to_owned()];
    let connections = list(body, "connections")?;
    if connections.is_empty() {
        lines.push("  no turns".to_owned());
    }
    let known = |entry: &Value| entry["cost_reported"].as_bool().ok_or(RemoteError::Answer);
    let mut rows = Vec::new();
    let mut unreported = 0_usize;
    for entry in connections {
        rows.push(vec![
            login_label(entry),
            turns_text(number(entry, "turns")?),
            known_dollars(number(entry, "cost_micro_usd")?, known(entry)?),
        ]);
        for project in list(entry, "projects")? {
            let reported = known(project)?;
            if !reported {
                unreported += 1;
            }
            rows.push(vec![
                format!(
                    "  {}",
                    output::escape_control(text(project, "slug").ok_or(RemoteError::Answer)?)
                ),
                turns_text(number(project, "turns")?),
                known_dollars(number(project, "cost_micro_usd")?, reported),
            ]);
        }
    }
    lines.extend(table(&rows, &[2]));
    if unreported > 0 {
        lines.push(format!(
            "{} turns that reported no cost; a connection's amount leaves them out.",
            output::count(unreported, "project share has", "project shares have")
        ));
    }
    let skipped: Vec<String> = list(body, "not_counted")?
        .iter()
        .filter_map(Value::as_str)
        .map(output::escape_control)
        .collect();
    if !skipped.is_empty() {
        lines.push(format!(
            "Not counted, because the daemon has them not open or could not read them: {}.",
            skipped.join(", ")
        ));
    }
    Ok(lines)
}

fn json_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    serde_json::to_string_pretty(&response.body)
        .map(|text| vec![text])
        .map_err(|_| RemoteError::Answer)
}

/// `$5.87`; the daemon counts millionths of a US dollar.
pub(super) fn dollars(micro: u64) -> String {
    let cents = micro.saturating_add(5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// `980`, `64.5k`, `1.2M`, `2.01B` or `1.25T` tokens: thousands and millions with one decimal, billions and trillions with two, as the web's cost view writes them. A count that rounds up to 1000 of a unit shows in the next unit, so no text reads `1000.0M`.
pub(super) fn tokens_text(count: u64) -> String {
    // The count in `unit`s, rounded half up to `parts` parts of a unit.
    let rounded = |unit: u64, parts: u64| {
        let unit = u128::from(unit);
        (u128::from(count) * u128::from(parts) + unit / 2) / unit
    };
    if count < 1_000 {
        return count.to_string();
    }
    let thousands = rounded(1_000, 10);
    if thousands < 10_000 {
        return format!("{}.{}k", thousands / 10, thousands % 10);
    }
    let millions = rounded(1_000_000, 10);
    if millions < 10_000 {
        return format!("{}.{}M", millions / 10, millions % 10);
    }
    let billions = rounded(1_000_000_000, 100);
    if billions < 100_000 {
        return format!("{}.{:02}B", billions / 100, billions % 100);
    }
    let trillions = rounded(1_000_000_000_000, 100);
    format!("{}.{:02}T", trillions / 100, trillions % 100)
}

/// The total of the `tokens` of `value`.
fn token_total(value: &Value) -> Result<u64, RemoteError> {
    number(&value["tokens"], "total")
}

/// Whether the measurements that `belongs` picks reported their tokens: known when one of their turns did, or when they hold no turn.
fn tokens_reported(report: &Value, belongs: impl Fn(&Value) -> bool) -> Result<bool, RemoteError> {
    let (mut reports, mut turns) = (0_u64, 0_u64);
    for row in list(report, "measurements")?
        .iter()
        .filter(|row| belongs(row))
    {
        reports = reports.saturating_add(number(row, "token_reports")?);
        turns = turns.saturating_add(number(row, "turns")?);
    }
    Ok(reports > 0 || turns == 0)
}

/// The line of the range's tokens: all of them, then the cache reads and writes, the output and the input the cache did not hold, then the model calls when a turn reported them; unavailable when no turn reported its usage.
fn tokens_line(report: &Value) -> Result<String, RemoteError> {
    if !tokens_reported(report, |_| true)? {
        return Ok("TOKENS  unavailable: no turn reported its usage".to_owned());
    }
    let tokens = &report["total"]["tokens"];
    let mut line = format!(
        "TOKENS  {} · {} cache read · {} cache write · {} output · {} input",
        tokens_text(number(tokens, "total")?),
        tokens_text(number(tokens, "cache_read")?),
        tokens_text(number(tokens, "cache_write")?),
        tokens_text(number(tokens, "output")?),
        tokens_text(number(tokens, "input")?)
    );
    if let Some(calls) = calls_text(report)? {
        line.push_str(" · ");
        line.push_str(&calls);
    }
    Ok(line)
}

/// The requests the workers' own models made in the turns that reported them, with how many turns those are when others did not; `None` when no turn reported them, which is unknown, not zero.
fn calls_text(report: &Value) -> Result<Option<String>, RemoteError> {
    let (mut calls, mut reports, mut turns) = (0_u64, 0_u64, 0_u64);
    for row in list(report, "measurements")? {
        reports = reports.saturating_add(number(row, "call_reports")?);
        turns = turns.saturating_add(number(row, "turns")?);
        calls = calls.saturating_add(row["model_calls"].as_u64().unwrap_or(0));
    }
    if reports == 0 {
        return Ok(None);
    }
    let noun = if calls == 1 {
        "model call"
    } else {
        "model calls"
    };
    Ok(Some(if reports < turns {
        format!("{calls} {noun} in {reports} of {}", turns_text(turns))
    } else {
        format!("{calls} {noun}")
    }))
}

fn number(value: &Value, key: &str) -> Result<u64, RemoteError> {
    value[key].as_u64().ok_or(RemoteError::Answer)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str()
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, RemoteError> {
    value[key].as_array().ok_or(RemoteError::Answer)
}

fn share(part: u64, total: u64) -> String {
    if total == 0 {
        return "0%".to_owned();
    }
    let percent = (u128::from(part) * 100 + u128::from(total) / 2) / u128::from(total);
    format!("{percent}%")
}

fn role_name(role: &str) -> &str {
    match role {
        "area_lead" => "Area leads",
        "review_lead" => "Review lead",
        "task_worker" => "Task workers",
        "reviewer" => "Reviewers",
        other => other,
    }
}

fn one_role(role: &str) -> &str {
    match role {
        "area_lead" => "area lead",
        "review_lead" => "review lead",
        "task_worker" => "task worker",
        other => other,
    }
}

/// Rows of cells, each column padded to its widest cell; the cells of `right` columns are aligned to the right.
fn table(rows: &[Vec<String>], right: &[usize]) -> Vec<String> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    let width = widths[column];
                    if right.contains(&column) {
                        format!("{cell:>width$}")
                    } else {
                        format!("{cell:<width$}")
                    }
                })
                .collect();
            format!("  {}", cells.join("   ").trim_end())
        })
        .collect()
}

/// A table whose first row is its heading, which starts at the margin as the section headings do; its first cell keeps the column's width.
fn headed_table(rows: &[Vec<String>], right: &[usize]) -> Vec<String> {
    let mut lines = table(rows, right);
    let width = rows
        .iter()
        .filter_map(|row| row.first())
        .map(|cell| cell.chars().count())
        .max()
        .unwrap_or(0);
    if let Some(heading) = lines.first_mut()
        && let (Some(first), Some(rest)) = (heading.get(2..2 + width), heading.get(2 + width..))
    {
        *heading = format!("{first}  {rest}").trim_end().to_owned();
    }
    lines
}

fn workers_text(count: u64) -> String {
    output::count(
        usize::try_from(count).unwrap_or(usize::MAX),
        "worker",
        "workers",
    )
}

fn turns_text(count: u64) -> String {
    output::count(
        usize::try_from(count).unwrap_or(usize::MAX),
        "turn",
        "turns",
    )
}

/// The line under the project line: when the first turn in the range ended, as `time` reads it, how many workers ran turns and how many turns there were.
fn since_line(report: &Value, time: &dyn Fn(Timestamp) -> String) -> Result<String, RemoteError> {
    let total = &report["total"];
    let counts = format!(
        "{} · {}",
        workers_text(number(total, "workers")?),
        turns_text(number(total, "turns")?)
    );
    Ok(match report["first_turn_at"].as_i64() {
        Some(first) => {
            let first = Timestamp::from_millis(first).map_err(|_| RemoteError::Answer)?;
            format!("since {} · {counts}", time(first))
        }
        None => counts,
    })
}

fn by_role(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let mut rows = Vec::new();
    for entry in list(report, "by_role")? {
        let cost = number(entry, "cost_micro_usd")?;
        let role = text(entry, "role").ok_or(RemoteError::Answer)?;
        let [money, part] = money_cells(cost, reported(report, |row| row["role"] == role)?, total);
        rows.push(vec![
            role_name(role).to_owned(),
            money,
            part,
            format!("{} tokens", tokens_text(token_total(entry)?)),
            workers_text(number(entry, "workers")?),
        ]);
    }
    let mut lines = vec!["BY ROLE".to_owned()];
    lines.extend(table(&rows, &[1, 2, 3]));
    Ok(lines)
}

fn by_area(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let mut rows = Vec::new();
    for entry in list(report, "by_area")? {
        let cost = number(entry, "cost_micro_usd")?;
        let [money, part] = money_cells(
            cost,
            reported(report, |row| row["area"] == entry["area"])?,
            total,
        );
        rows.push(vec![
            text(entry, "area")
                .map_or_else(|| "Reviews (all areas)".to_owned(), output::escape_control),
            money,
            part,
        ]);
    }
    let mut lines = vec!["BY AREA".to_owned()];
    if rows.is_empty() {
        lines.push("  no turns".to_owned());
    }
    lines.extend(table(&rows, &[1, 2]));
    Ok(lines)
}

fn by_model(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let mut rows = Vec::new();
    for entry in list(report, "by_model")? {
        let cost = number(entry, "cost_micro_usd")?;
        let [money, part] = money_cells(
            cost,
            reported(report, |row| row["model"] == entry["model"])?,
            total,
        );
        rows.push(vec![
            text(entry, "model").map_or_else(|| "unknown".to_owned(), output::escape_control),
            turns_text(number(entry, "turns")?),
            money,
            part,
        ]);
    }
    let mut lines = vec!["BY MODEL".to_owned()];
    if rows.is_empty() {
        lines.push("  no turns".to_owned());
    }
    lines.extend(table(&rows, &[2, 3]));
    lines.push(String::new());
    lines.extend(launched_models(report)?);
    Ok(lines)
}

/// The model each launch asked for beside the model the runtime reported for its turns, with their turns and cost. A pair whose names differ but name one model, such as a dated name, is the same model; an alias the runtime resolved differs by name.
fn launched_models(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    type Pair = (Option<String>, Option<String>);
    let mut pairs: Vec<(Pair, Vec<&Value>)> = Vec::new();
    for row in list(report, "measurements")? {
        let key = (
            text(row, "launch_model").map(str::to_owned),
            text(row, "model").map(str::to_owned),
        );
        match pairs.iter_mut().find(|(seen, _)| *seen == key) {
            Some((_, rows)) => rows.push(row),
            None => pairs.push((key, vec![row])),
        }
    }
    let mut rows = vec![
        ["REQUESTED", "REPORTED", "TURNS", "COST", "SHARE", "MATCH"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for ((asked, reported), group) in &pairs {
        let (mut turns, mut cost, mut reports, mut expected) = (0_u64, 0_u64, 0_u64, 0_u64);
        for row in group {
            turns = turns.saturating_add(number(row, "turns")?);
            cost = cost.saturating_add(row["cost_micro_usd"].as_u64().unwrap_or(0));
            reports = reports.saturating_add(number(row, "cost_reports")?);
            expected = expected
                .saturating_add(number(row, "turns")?)
                .saturating_add(number(row, "interrupted")?);
        }
        let [money, part] = money_cells(cost, reports > 0 || expected == 0, total);
        let name = |model: &Option<String>, none: &str| {
            model
                .as_deref()
                .map_or_else(|| none.to_owned(), output::escape_control)
        };
        rows.push(vec![
            name(asked, "not recorded"),
            name(reported, "unknown"),
            turns.to_string(),
            money,
            part,
            match (asked, reported) {
                (Some(asked), Some(reported)) if fold_core::roles::same_model(asked, reported) => {
                    "same".to_owned()
                }
                (Some(_), Some(_)) => "differs".to_owned(),
                _ => "-".to_owned(),
            },
        ]);
    }
    let mut lines = headed_table(&rows, &[2, 3, 4]);
    if pairs.is_empty() {
        lines.push("  no turns".to_owned());
    }
    lines.push("Requested is the model a launch passed; not recorded is a launch fold has no record of or that left the model to Claude Code. An alias that the runtime resolved, such as sonnet, differs by name.".to_owned());
    Ok(lines)
}

fn by_worker(report: &Value) -> Result<Vec<String>, RemoteError> {
    let mut rows = vec![
        ["WORKER", "ROLE", "AREA", "MODEL", "TURNS", "COST"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for entry in list(report, "workers")? {
        let name = text(entry, "name").ok_or(RemoteError::Answer)?;
        rows.push(vec![
            output::escape_control(name),
            one_role(text(entry, "role").ok_or(RemoteError::Answer)?).to_owned(),
            text(entry, "area").map_or_else(|| "-".to_owned(), output::escape_control),
            text(entry, "model").map_or_else(|| "-".to_owned(), output::escape_control),
            number(entry, "turns")?.to_string(),
            known_dollars(
                number(entry, "cost_micro_usd")?,
                reported(report, |row| row["worker"] == name)?,
            ),
        ]);
    }
    let mut lines = headed_table(&rows, &[4, 5]);
    if rows.len() == 1 {
        lines.push("  no turns".to_owned());
    }
    lines.push("Stopped, restarted and failed workers keep their turns.".to_owned());
    Ok(lines)
}

/// The build, review and total cells of a task's cost in `amounts`, from the measurements of `report` that `belongs` picks: a part whose turns reported no cost is `unavailable`, and a task with no review reads `-` for it.
fn task_parts(
    report: &Value,
    amounts: &Value,
    belongs: impl Fn(&Value) -> bool,
) -> Result<[String; 3], RemoteError> {
    let belongs = &belongs;
    let part = |name: &'static str| move |row: &Value| belongs(row) && row["part"] == name;
    let review = number(amounts, "review_micro_usd")?;
    let review_known = reported(report, part("review"))?;
    Ok([
        known_dollars(
            number(amounts, "build_micro_usd")?,
            reported(report, part("build"))?,
        ),
        if review == 0 && review_known {
            "-".to_owned()
        } else {
            known_dollars(review, review_known)
        },
        known_dollars(
            number(amounts, "total_micro_usd")?,
            reported(report, belongs)?,
        ),
    ])
}

/// The tasks table, the most expensive first; `limit` leaves out the rest with a line that says how to list them.
fn by_task(report: &Value, limit: Option<usize>) -> Result<Vec<String>, RemoteError> {
    let tasks = list(report, "tasks")?;
    let heading = if limit.is_some() {
        "TOP TASKS"
    } else {
        "TASKS"
    };
    let mut rows = vec![
        [heading, "BUILD", "REVIEW", "TOTAL", "TOKENS"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for entry in tasks.iter().take(limit.unwrap_or(usize::MAX)) {
        let task = text(entry, "task").ok_or(RemoteError::Answer)?;
        let [build, review, total] = task_parts(report, entry, |row| row["task"] == task)?;
        rows.push(vec![
            format!(
                "{task} {}",
                output::escape_control(text(entry, "title").unwrap_or_default())
            ),
            build,
            review,
            total,
            tokens_text(token_total(entry)?),
        ]);
    }
    let mut lines = headed_table(&rows, &[1, 2, 3, 4]);
    if tasks.is_empty() {
        lines.push("  no task has a turn yet".to_owned());
    }
    if let Some(limit) = limit
        && tasks.len() > limit
    {
        lines.push(format!(
            "  {} more; fld cost --by task lists every task",
            tasks.len() - limit
        ));
    }
    Ok(lines)
}

/// The cost of `amount`, an amount of the cost view.
fn amount_cost(amount: &Value) -> Result<u64, RemoteError> {
    number(amount, "cost_micro_usd")
}

/// Whether the measurements that `belongs` picks reported a cost: known when one of their turns did, or when they hold no turn at all.
fn reported(report: &Value, belongs: impl Fn(&Value) -> bool) -> Result<bool, RemoteError> {
    let (mut reports, mut expected) = (0_u64, 0_u64);
    for row in list(report, "measurements")?
        .iter()
        .filter(|row| belongs(row))
    {
        reports = reports.saturating_add(number(row, "cost_reports")?);
        expected = expected
            .saturating_add(number(row, "turns")?)
            .saturating_add(number(row, "interrupted")?);
    }
    Ok(reports > 0 || expected == 0)
}

/// Whether a measurement is shared work, which belongs to no goal even when its turns name an owner.
fn is_shared(row: &Value) -> bool {
    row["phase"] == "shared"
}

/// Whether a measurement belongs to `goal`, and to `version` and `milestone` when they are given.
fn owned_by(row: &Value, goal: &str, version: Option<u64>, milestone: Option<&str>) -> bool {
    !is_shared(row)
        && row["goal"] == goal
        && version.is_none_or(|version| row["goal_version"].as_u64() == Some(version))
        && milestone.is_none_or(|milestone| row["milestone"] == milestone)
}

/// Whether a measurement is task work without a recorded owner.
fn unattributed(row: &Value) -> bool {
    !is_shared(row) && row["goal"].is_null()
}

/// The cells of an amount and its share of `total`: unknown amounts read `unavailable` with no share.
fn money_cells(cost: u64, known: bool, total: u64) -> [String; 2] {
    if known {
        [dollars(cost), share(cost, total)]
    } else {
        [known_dollars(cost, false), "-".to_owned()]
    }
}

/// The line that shows the attribution adds up: what goals own, what is shared and what has no owner, against the total.
fn reconciliation(report: &Value) -> Result<String, RemoteError> {
    let split = &report["attribution"];
    let mut owned = 0_u64;
    for entry in list(split, "owned")? {
        owned = owned.saturating_add(amount_cost(&entry["amount"])?);
    }
    let goals_known = reported(report, |row| !is_shared(row) && !row["goal"].is_null())?;
    Ok(format!(
        "goals {} + shared {} + unattributed {} = {}",
        known_dollars(owned, goals_known),
        known_dollars(amount_cost(&split["shared"])?, reported(report, is_shared)?),
        known_dollars(
            amount_cost(&split["unattributed"])?,
            reported(report, unattributed)?
        ),
        known_dollars(
            number(&report["total"], "cost_micro_usd")?,
            reported(report, |_| true)?
        )
    ))
}

const SHARED_LABEL: &str = "Shared (leads, main, batches)";
const UNATTRIBUTED_LABEL: &str = "Unattributed (no recorded goal)";

/// The goals, the most expensive first, then the shared work and the task work of no goal.
fn by_goal(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let split = &report["attribution"];
    let mut goals: Vec<(String, u64)> = Vec::new();
    for entry in list(split, "owned")? {
        let goal = text(entry, "goal").ok_or(RemoteError::Answer)?;
        let cost = amount_cost(&entry["amount"])?;
        match goals.iter_mut().find(|(name, _)| name == goal) {
            Some((_, sum)) => *sum = sum.saturating_add(cost),
            None => goals.push((goal.to_owned(), cost)),
        }
    }
    goals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut rows = Vec::new();
    for (goal, cost) in goals {
        let known = reported(report, |row| owned_by(row, &goal, None, None))?;
        let [money, part] = money_cells(cost, known, total);
        rows.push(vec![goal, money, part]);
    }
    for (label, key, belongs) in [
        (SHARED_LABEL, "shared", is_shared as fn(&Value) -> bool),
        (UNATTRIBUTED_LABEL, "unattributed", unattributed),
    ] {
        let cost = amount_cost(&split[key])?;
        let [money, part] = money_cells(cost, reported(report, belongs)?, total);
        rows.push(vec![label.to_owned(), money, part]);
    }
    let mut lines = vec!["BY GOAL".to_owned()];
    lines.extend(table(&rows, &[1, 2]));
    lines.push(reconciliation(report)?);
    Ok(lines)
}

/// Each goal version's milestones, in goal and milestone order.
fn by_milestone(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let split = &report["attribution"];
    let mut rows = Vec::new();
    for entry in list(split, "owned")? {
        let amount = &entry["amount"];
        let goal = text(entry, "goal").ok_or(RemoteError::Answer)?;
        let version = number(entry, "goal_version")?;
        let milestone = text(entry, "milestone").ok_or(RemoteError::Answer)?;
        let known = reported(report, |row| {
            owned_by(row, goal, Some(version), Some(milestone))
        })?;
        let [money, part] = money_cells(amount_cost(amount)?, known, total);
        rows.push(vec![
            format!("{goal} v{version} · {milestone}"),
            turns_text(number(amount, "turns")?),
            money,
            part,
        ]);
    }
    for (label, key, belongs) in [
        (SHARED_LABEL, "shared", is_shared as fn(&Value) -> bool),
        (UNATTRIBUTED_LABEL, "unattributed", unattributed),
    ] {
        let amount = &split[key];
        let [money, part] = money_cells(amount_cost(amount)?, reported(report, belongs)?, total);
        rows.push(vec![
            label.to_owned(),
            turns_text(number(amount, "turns")?),
            money,
            part,
        ]);
    }
    let mut lines = vec!["BY MILESTONE".to_owned()];
    lines.extend(table(&rows, &[2, 3]));
    lines.push(reconciliation(report)?);
    Ok(lines)
}

const REWORK_CAUSES: [(&str, &str); 4] = [
    ("changes", "review asked for changes"),
    ("checks", "checks failed"),
    ("both", "changes and checks"),
    ("unknown", "cause not recorded"),
];

const REVIEW_KINDS: [(&str, &str); 4] = [
    ("initial", "first version"),
    ("revision", "later version"),
    ("conflict_only", "conflict only"),
    ("unknown", "version not recorded"),
];

/// The sum of the parts of a rework or review split.
fn split_total(split: &Value, parts: &[(&str, &str)]) -> Result<u64, RemoteError> {
    parts.iter().try_fold(0_u64, |sum, (key, _)| {
        Ok(sum.saturating_add(amount_cost(&split[*key])?))
    })
}

/// The known cost of the measurements that `belongs` picks.
fn measured_cost(report: &Value, belongs: impl Fn(&Value) -> bool) -> Result<u64, RemoteError> {
    let mut sum = 0_u64;
    for row in list(report, "measurements")?
        .iter()
        .filter(|row| belongs(row))
    {
        sum = sum.saturating_add(row["cost_micro_usd"].as_u64().unwrap_or(0));
    }
    Ok(sum)
}

/// Whether a shared measurement is the coordination of a lead or the supervised main, rather than a worker's turn with several subjects.
fn coordinates(row: &Value) -> bool {
    is_shared(row)
        && matches!(
            text(row, "role"),
            Some("area_lead" | "review_lead" | "main")
        )
}

/// The phases of the turns, with rework by its cause, review by the version it reviewed, and shared work split into the coordination of leads and the main agent and the turns of workers with several subjects.
fn by_phase(report: &Value) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let rework = &report["rework"];
    let row = |label: String, cost: u64, known: bool| {
        let [money, part] = money_cells(cost, known, total);
        vec![label, money, part]
    };
    let phase = |name: &'static str| move |row: &Value| row["phase"] == name;
    let mut rows = vec![row(
        "Build".to_owned(),
        amount_cost(&rework["build"])?,
        reported(report, phase("build"))?,
    )];
    for (heading, key, parts, field) in [
        ("Rework", "rework", &REWORK_CAUSES, "rework_cause"),
        ("Review", "review", &REVIEW_KINDS, "review_kind"),
    ] {
        let split = &rework[key];
        rows.push(row(
            heading.to_owned(),
            split_total(split, parts)?,
            reported(report, phase(key))?,
        ));
        for (part, label) in parts {
            let known = reported(report, |row| {
                row["phase"] == key
                    && if *part == "unknown" {
                        row[field].is_null()
                    } else {
                        row[field] == *part
                    }
            })?;
            rows.push(row(
                format!("  {label}"),
                amount_cost(&split[*part])?,
                known,
            ));
        }
    }
    rows.push(row(
        "Shared".to_owned(),
        measured_cost(report, is_shared)?,
        reported(report, is_shared)?,
    ));
    let several = |row: &Value| is_shared(row) && !coordinates(row);
    rows.push(row(
        "  coordination (leads, main)".to_owned(),
        measured_cost(report, coordinates)?,
        reported(report, coordinates)?,
    ));
    rows.push(row(
        "  workers with several subjects".to_owned(),
        measured_cost(report, several)?,
        reported(report, several)?,
    ));
    rows.push(row(
        "Unknown phase".to_owned(),
        measured_cost(report, phase("unknown"))?,
        reported(report, phase("unknown"))?,
    ));
    let mut lines = vec!["BY PHASE".to_owned()];
    lines.extend(table(&rows, &[1, 2]));
    let fixes = number(rework, "reviewer_fix_versions")?;
    lines.push(format!(
        "Reviewer fixes made {}.",
        output::count(
            usize::try_from(fixes).unwrap_or(usize::MAX),
            "version",
            "versions"
        )
    ));
    Ok(lines)
}

/// The dollars of `micro`, or `unavailable` when no turn behind them reported a cost: unknown is never $0.
fn known_dollars(micro: u64, known: bool) -> String {
    if known {
        dollars(micro)
    } else {
        "unavailable".to_owned()
    }
}

/// `3 of 4`: reports out of the turns that could have one.
fn reports_text(reports: u64, expected: u64) -> String {
    format!("{reports} of {expected}")
}

/// The launch runtimes, with how many of their turns reported a cost.
fn by_runtime(report: &Value) -> Result<Vec<String>, RemoteError> {
    by_measurement(report, "BY RUNTIME", |row| {
        match text(row, "runtime") {
            Some("claude") => "Claude Code",
            Some("omp") => "omp",
            _ => "Unknown runtime",
        }
        .to_owned()
    })
}

/// The split by the login that ran the turns, as their launch recorded it: the account and its harness, never the project's current selection. An account removed and added again under the same name is another login, so its time of adding tells the two apart.
fn by_account(report: &Value) -> Result<Vec<String>, RemoteError> {
    by_measurement(report, "BY ACCOUNT", login_label)
}

/// `work-a (added 2026-09-21 14:13 UTC) · omp on openai-codex`: the account of a measurement or a connection, the time it was added and its harness.
fn login_label(row: &Value) -> String {
    let Some(account) = text(row, "account") else {
        return "No recorded login".to_owned();
    };
    let harness = match text(row, "runtime") {
        Some("omp") => format!(
            "omp on {}",
            text(row, "provider")
                .map_or_else(|| "an unknown provider".to_owned(), output::escape_control)
        ),
        _ => "Claude Code".to_owned(),
    };
    let added = row["account_added_at"]
        .as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map_or_else(String::new, |at| {
            format!(" (added {} UTC)", at.format("%Y-%m-%d %H:%M"))
        });
    format!("{}{added} · {harness}", output::escape_control(account))
}

/// The measurements summed under the label `label_of` gives each, the most expensive first, with their turns, cost, share and cost report coverage.
fn by_measurement(
    report: &Value,
    title: &str,
    label_of: impl Fn(&Value) -> String,
) -> Result<Vec<String>, RemoteError> {
    let total = number(&report["total"], "cost_micro_usd")?;
    let mut runtimes: Vec<(String, u64, u64, u64, u64)> = Vec::new();
    for row in list(report, "measurements")? {
        let label = label_of(row);
        let index = match runtimes.iter().position(|entry| entry.0 == label) {
            Some(index) => index,
            None => {
                runtimes.push((label, 0, 0, 0, 0));
                runtimes.len() - 1
            }
        };
        let entry = &mut runtimes[index];
        entry.1 = entry
            .1
            .saturating_add(row["cost_micro_usd"].as_u64().unwrap_or(0));
        entry.2 = entry.2.saturating_add(number(row, "turns")?);
        entry.3 = entry.3.saturating_add(number(row, "cost_reports")?);
        entry.4 = entry
            .4
            .saturating_add(number(row, "turns")?)
            .saturating_add(number(row, "interrupted")?);
    }
    runtimes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows: Vec<Vec<String>> = runtimes
        .into_iter()
        .map(|(label, cost, turns, reports, expected)| {
            let known = reports > 0 || expected == 0;
            vec![
                label,
                turns_text(turns),
                known_dollars(cost, known),
                if known {
                    share(cost, total)
                } else {
                    "-".to_owned()
                },
                format!("cost reports {}", reports_text(reports, expected)),
            ]
        })
        .collect();
    let mut lines = vec![title.to_owned()];
    if rows.is_empty() {
        lines.push("  no turns".to_owned());
    }
    lines.extend(table(&rows, &[2, 3]));
    Ok(lines)
}

/// The advisor's use by caller model, summed over measurements the way the web's cost view sums them: unknown tokens and dollars stay unknown.
#[derive(Default)]
struct AdvisorSum {
    turns: u64,
    not_applicable: u64,
    reports: u64,
    calls: u64,
    tokens: Option<u64>,
    cost: Option<u64>,
    models: Option<Vec<(String, u64)>>,
}

impl AdvisorSum {
    fn new() -> Self {
        Self {
            tokens: Some(0),
            cost: Some(0),
            models: Some(Vec::new()),
            ..Self::default()
        }
    }

    fn add(&mut self, row: &Value) -> Result<(), RemoteError> {
        let turns = number(row, "turns")?;
        self.turns = self.turns.saturating_add(turns);
        let advisor = &row["advisor"];
        match text(advisor, "status") {
            Some("not_applicable") => {
                self.not_applicable = self.not_applicable.saturating_add(turns);
                return Ok(());
            }
            Some("unavailable") => return Ok(()),
            Some("measured") => {}
            _ => return Err(RemoteError::Answer),
        }
        self.reports = self.reports.saturating_add(number(advisor, "reports")?);
        self.calls = self.calls.saturating_add(number(advisor, "calls")?);
        let tokens = advisor["tokens"]["total"].as_u64();
        self.tokens = self.tokens.zip(tokens).map(|(a, b)| a.saturating_add(b));
        let cost = advisor["cost_micro_usd"].as_u64();
        self.cost = self.cost.zip(cost).map(|(a, b)| a.saturating_add(b));
        match advisor["models"].as_array() {
            None => self.models = None,
            Some(rows) => {
                if let Some(models) = &mut self.models {
                    for entry in rows {
                        let name = text(entry, "model").unwrap_or("unnamed model");
                        let calls = number(entry, "calls")?;
                        match models.iter_mut().find(|(seen, _)| seen == name) {
                            Some((_, sum)) => *sum = sum.saturating_add(calls),
                            None => models.push((output::escape_control(name), calls)),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The cells after the caller of a caller whose turns made advisor calls: the advisor's models, its consultations, tokens, own cost and coverage.
    fn cells(&self) -> Vec<String> {
        let applicable = self.turns.saturating_sub(self.not_applicable);
        let models = match &self.models {
            None => "unknown".to_owned(),
            Some(models) if models.is_empty() => "-".to_owned(),
            Some(models) => models
                .iter()
                .map(|(name, calls)| format!("{name} ×{calls}"))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let cost = match self.cost {
            Some(cost) => dollars(cost),
            None => "not separable".to_owned(),
        };
        vec![
            models,
            self.calls.to_string(),
            self.tokens
                .map_or_else(|| "unknown".to_owned(), tokens_text),
            cost,
            reports_text(self.reports, applicable),
        ]
    }
}

/// The advisor by caller model: its models, consultations, tokens, the equivalent of its own model when separable, and how many turns reported it. Only callers whose stored turns made advisor calls are listed, since fold gives no worker an advisor and records no advisor call for a new turn.
fn by_advisor(report: &Value) -> Result<Vec<String>, RemoteError> {
    let mut callers: Vec<(String, AdvisorSum)> = Vec::new();
    for row in list(report, "measurements")? {
        let caller =
            text(row, "model").map_or_else(|| "unknown".to_owned(), output::escape_control);
        let index = match callers.iter().position(|(name, _)| *name == caller) {
            Some(index) => index,
            None => {
                callers.push((caller, AdvisorSum::new()));
                callers.len() - 1
            }
        };
        callers[index].1.add(row)?;
    }
    callers.retain(|(_, sum)| sum.calls > 0);
    callers.sort_by(|a, b| a.0.cmp(&b.0));
    if callers.is_empty() {
        return Ok(vec!["  no stored turn made an advisor call".to_owned()]);
    }
    let mut rows = vec![
        [
            "CALLER",
            "ADVISOR",
            "CONSULTATIONS",
            "TOKENS",
            "OWN COST",
            "REPORTS",
        ]
        .map(str::to_owned)
        .to_vec(),
    ];
    for (caller, sum) in &callers {
        let mut row = vec![caller.clone()];
        row.extend(sum.cells());
        rows.push(row);
    }
    let mut lines = headed_table(&rows, &[2, 3, 4]);
    lines.push(
        "The advisor's cost is part of its caller's turns; it never adds to the totals.".to_owned(),
    );
    Ok(lines)
}

/// What `fld cost --goal` prints: the goal's total, its parts by version, milestone and phase, its rework and review, and its task work with no recorded owner.
/// `45 min`, `3 h 20 min` or `2 d 4 h`: a time span of whole minutes.
fn span_text(millis: i64) -> String {
    let minutes = millis.max(0) / 60_000;
    match minutes {
        0 => "under 1 min".to_owned(),
        1..60 => format!("{minutes} min"),
        60..1_440 => format!("{} h {} min", minutes / 60, minutes % 60),
        _ => format!("{} d {} h", minutes / 1_440, minutes % 1_440 / 60),
    }
}

/// The line of a goal's verified criteria, from its progress answer: unavailable when the daemon gives no progress, such as for a goal without an approved version.
fn criteria_line(progress: &Response, time: &dyn Fn(Timestamp) -> String) -> String {
    let body = &progress.body;
    match (
        progress.is_success(),
        body["verified"].as_u64(),
        body["required"].as_u64(),
    ) {
        (true, Some(verified), Some(required)) => {
            let version = body["version"]
                .as_u64()
                .map_or_else(String::new, |version| format!(" of v{version}"));
            let achieved = body["achieved_at"]
                .as_i64()
                .and_then(|at| Timestamp::from_millis(at).ok())
                .map_or_else(String::new, |at| format!(" · achieved {}", time(at)));
            format!("Verified criteria{version}: {verified} of {required} required{achieved}")
        }
        _ => "Verified criteria: unavailable".to_owned(),
    }
}

/// The line of the time the goal's work took: from the end of its first turn to its achievement, or to the end of its latest turn while it is not achieved.
fn elapsed_line(report: &Value, progress: &Response) -> String {
    let at = |value: &Value| value.as_i64();
    let achieved = progress
        .is_success()
        .then(|| at(&progress.body["achieved_at"]))
        .flatten();
    match (at(&report["first_turn_at"]), at(&report["last_turn_at"])) {
        (Some(first), Some(last)) => match achieved {
            Some(achieved) if achieved >= first => format!(
                "Elapsed: {} from the end of the first turn to the achievement",
                span_text(achieved - first)
            ),
            _ => format!(
                "Elapsed: {} from the end of the first turn to the end of the latest",
                span_text(last - first)
            ),
        },
        _ => "Elapsed: no turn yet".to_owned(),
    }
}

fn goal_lines(
    response: &Response,
    progress: &Response,
    time: &dyn Fn(Timestamp) -> String,
) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let report = &response.body;
    let total = number(&report["total"], "cost_micro_usd")?;
    let (mut cost_reports, mut cost_expected, mut token_reports, mut turns) = (0, 0, 0, 0);
    for row in list(report, "measurements")? {
        cost_reports += number(row, "cost_reports")?;
        cost_expected += number(row, "turns")? + number(row, "interrupted")?;
        token_reports += number(row, "token_reports")?;
        turns += number(row, "turns")?;
    }
    // Without a cost report every amount here is unknown, not zero.
    let known = cost_reports > 0 || cost_expected == 0;
    let money = |micro: u64| known_dollars(micro, known);
    let mut lines = vec![
        format!(
            "{}  {}  owned {} · unattributed {} · {}",
            text(report, "goal").ok_or(RemoteError::Answer)?,
            money(total),
            money(amount_cost(&report["owned_total"])?),
            money(amount_cost(&report["unattributed_total"])?),
            turns_text(number(&report["total"], "turns")?)
        ),
        format!(
            "Cost reports: {} · Token reports: {}",
            reports_text(cost_reports, cost_expected),
            reports_text(token_reports, turns)
        ),
        criteria_line(progress, time),
        elapsed_line(report, progress),
        String::new(),
    ];
    let mut rows = vec![
        ["MILESTONE", "PHASE", "TURNS", "COST"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for entry in list(report, "owned")? {
        let amount = &entry["amount"];
        rows.push(vec![
            format!(
                "v{} · {}",
                number(entry, "goal_version")?,
                text(entry, "milestone").ok_or(RemoteError::Answer)?
            ),
            text(entry, "phase").ok_or(RemoteError::Answer)?.to_owned(),
            number(amount, "turns")?.to_string(),
            money(amount_cost(amount)?),
        ]);
    }
    lines.extend(headed_table(&rows, &[2, 3]));
    if rows.len() == 1 {
        lines.push("  no turn has this goal as its owner".to_owned());
    }
    let rework = &report["rework"];
    let parts = |split: &Value, names: &[(&str, &str)]| -> Result<String, RemoteError> {
        names
            .iter()
            .map(|(key, label)| Ok(format!("{label} {}", money(amount_cost(&split[*key])?))))
            .collect::<Result<Vec<_>, RemoteError>>()
            .map(|parts| parts.join(" · "))
    };
    let reworked = split_total(&rework["rework"], &REWORK_CAUSES)?;
    lines.push(String::new());
    lines.push(format!(
        "REWORK  {} ({} of the goal) · {}",
        money(reworked),
        if known {
            share(reworked, total)
        } else {
            "-".to_owned()
        },
        parts(&rework["rework"], &REWORK_CAUSES)?
    ));
    lines.push(format!(
        "REVIEW  {} · {} · reviewer fixes made {}",
        money(split_total(&rework["review"], &REVIEW_KINDS)?),
        parts(&rework["review"], &REVIEW_KINDS)?,
        output::count(
            usize::try_from(number(rework, "reviewer_fix_versions")?).unwrap_or(usize::MAX),
            "version",
            "versions"
        )
    ));
    let unattributed = list(report, "unattributed")?;
    if !unattributed.is_empty() {
        lines.push(String::new());
        lines.push("UNATTRIBUTED  the goal's tasks with no recorded owner".to_owned());
        let rows: Vec<Vec<String>> = unattributed
            .iter()
            .map(|entry| {
                Ok(vec![
                    format!(
                        "{} {}",
                        text(entry, "task").ok_or(RemoteError::Answer)?,
                        output::escape_control(text(entry, "title").unwrap_or_default())
                    ),
                    money(amount_cost(&entry["amount"])?),
                ])
            })
            .collect::<Result<_, RemoteError>>()?;
        lines.extend(table(&rows, &[1]));
    }
    lines.push(String::new());
    lines.push("Shared work of leads, the main agent and batches is in no goal.".to_owned());
    Ok(lines)
}

/// The sections after the project lines: the summary of role, area and top tasks, or the one split of `--by`.
fn sections(
    report: &Value,
    by: Option<Split>,
    main_supervised: bool,
) -> Result<Vec<String>, RemoteError> {
    let mut lines = Vec::new();
    let mut section = |part: Vec<String>| {
        lines.push(String::new());
        lines.extend(part);
    };
    match by {
        None => {
            section(by_role(report)?);
            section(by_area(report)?);
            section(by_task(report, Some(TOP_TASKS))?);
        }
        Some(Split::Role) => section(by_role(report)?),
        Some(Split::Area) => section(by_area(report)?),
        Some(Split::Model) => section(by_model(report)?),
        Some(Split::Worker) => section(by_worker(report)?),
        Some(Split::Task) => section(by_task(report, None)?),
        Some(Split::Goal) => section(by_goal(report)?),
        Some(Split::Milestone) => section(by_milestone(report)?),
        Some(Split::Phase) => section(by_phase(report)?),
        Some(Split::Runtime) => section(by_runtime(report)?),
        Some(Split::Account) => section(by_account(report)?),
        Some(Split::Advisor) => section(by_advisor(report)?),
    }
    main_note(&mut lines, main_supervised);
    Ok(lines)
}

/// Ends `lines` with the main agent's note when the main agent is the user's own session.
fn main_note(lines: &mut Vec<String>, main_supervised: bool) {
    if !main_supervised {
        lines.push(String::new());
        lines.push(MAIN_NOTE.to_owned());
    }
}

/// Whether the project's workers list says that fold runs the main agent as a supervised worker.
fn main_supervised(workers: &Response) -> Result<bool, RemoteError> {
    refusal(workers)?;
    workers.body["main_supervised"]
        .as_bool()
        .ok_or(RemoteError::Answer)
}

/// The total of a cost answer, or `unavailable` when none of its turns reported a cost.
fn total_dollars(report: &Value) -> Result<String, RemoteError> {
    Ok(known_dollars(
        number(&report["total"], "cost_micro_usd")?,
        reported(report, |_| true)?,
    ))
}

/// What `fld cost` prints without `--since`: the project's total of all time, today and the last 7 days, then the splits of all time.
fn summary_lines(
    all: &Response,
    today: &Response,
    week: &Response,
    by: Option<Split>,
    main_supervised: bool,
    time: &dyn Fn(Timestamp) -> String,
) -> Result<Vec<String>, RemoteError> {
    for response in [all, today, week] {
        refusal(response)?;
    }
    let cost = |response: &Response| total_dollars(&response.body);
    let mut lines = vec![
        format!(
            "COST  {} all time · {} today · {} last 7 days",
            cost(all)?,
            cost(today)?,
            cost(week)?
        ),
        since_line(&all.body, time)?,
        tokens_line(&all.body)?,
    ];
    lines.extend(sections(&all.body, by, main_supervised)?);
    lines.push(DAYS_NOTE.to_owned());
    Ok(lines)
}

/// What `fld cost --since` prints: the total since `start`, then the splits of that range; `time` writes the times.
fn range_lines(
    response: &Response,
    start: Timestamp,
    by: Option<Split>,
    main_supervised: bool,
    time: &dyn Fn(Timestamp) -> String,
) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let report = &response.body;
    let mut lines = vec![
        format!("COST  {} since {}", total_dollars(report)?, time(start)),
        since_line(report, time)?,
        tokens_line(report)?,
    ];
    lines.extend(sections(report, by, main_supervised)?);
    Ok(lines)
}

/// What `fld cost --task` prints: the task's total with its build and review parts, then one line per worker.
fn task_lines(response: &Response, main_supervised: bool) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let report = &response.body;
    let part = |name: &'static str| move |row: &Value| row["part"] == name;
    let mut lines = vec![format!(
        "{}  {}  build {} · review {} · {}",
        text(report, "task").ok_or(RemoteError::Answer)?,
        known_dollars(
            number(report, "total_micro_usd")?,
            reported(report, |_| true)?
        ),
        known_dollars(
            number(report, "build_micro_usd")?,
            reported(report, part("build"))?
        ),
        known_dollars(
            number(report, "review_micro_usd")?,
            reported(report, part("review"))?
        ),
        turns_text(number(report, "turns")?)
    )];
    let mut rows = Vec::new();
    for entry in list(report, "workers")? {
        let did = match text(entry, "part") {
            Some("review") => {
                let proposals: Vec<&str> = list(entry, "proposals")?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                if proposals.is_empty() {
                    "review".to_owned()
                } else {
                    format!("review of {}", proposals.join(", "))
                }
            }
            Some("build") => "build".to_owned(),
            _ => return Err(RemoteError::Answer),
        };
        let name = text(entry, "name").ok_or(RemoteError::Answer)?;
        let known = reported(report, |row| {
            row["worker"] == name && row["part"] == entry["part"]
        })?;
        rows.push(vec![
            output::escape_control(name),
            format!(
                "{} · {} · {} · {did}",
                one_role(text(entry, "role").ok_or(RemoteError::Answer)?),
                text(entry, "model")
                    .map_or_else(|| "unknown model".to_owned(), output::escape_control),
                turns_text(number(entry, "turns")?)
            ),
            known_dollars(number(entry, "cost_micro_usd")?, known),
        ]);
    }
    if rows.is_empty() {
        lines.push("  no worker has worked on it yet".to_owned());
    }
    lines.extend(table(&rows, &[2]));
    main_note(&mut lines, main_supervised);
    Ok(lines)
}

/// What `fld cost --projects` prints: each project of the host that the daemon lets the caller read, with its cost of all time, today and the last 7 days, and their sum. An amount whose turns reported no cost is `unavailable` and is left out of the sum.
fn projects_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let mut rows = vec![
        ["PROJECT", "ALL TIME", "TODAY", "LAST 7 DAYS", "TOKENS"]
            .map(str::to_owned)
            .to_vec(),
    ];
    // Each column's sum of known amounts, and whether any amount of it was known.
    let mut sums = [(0_u64, false); 3];
    let mut tokens = 0_u64;
    let (mut missing, mut unreported) = (0_usize, 0_usize);
    let projects = list(&response.body, "projects")?;
    for project in projects {
        let name = output::escape_control(text(project, "name").ok_or(RemoteError::Answer)?);
        let cost = &project["overview"]["cost"];
        if cost.is_null() {
            missing += 1;
            let mut row = vec![name];
            row.extend(std::iter::repeat_n("unavailable".to_owned(), 4));
            rows.push(row);
            continue;
        }
        let mut row = vec![name];
        let mut known_all = true;
        for ((sum, any), range) in sums.iter_mut().zip(["all_time", "today", "week"]) {
            let amount = number(cost, &format!("{range}_micro_usd"))?;
            let known = cost[format!("{range}_reported")]
                .as_bool()
                .ok_or(RemoteError::Answer)?;
            if known {
                *sum = sum.saturating_add(amount);
                *any = true;
            }
            known_all &= known;
            row.push(known_dollars(amount, known));
        }
        if !known_all {
            unreported += 1;
        }
        let project_tokens = number(cost, "all_time_tokens")?;
        tokens = tokens.saturating_add(project_tokens);
        row.push(tokens_text(project_tokens));
        rows.push(row);
    }
    let mut lines = headed_table(&rows, &[1, 2, 3, 4]);
    if projects.is_empty() {
        lines.push("  no project".to_owned());
    }
    lines.push(String::new());
    // With no project read, the sums cover nothing, which is unknown, not zero.
    let none_read = !projects.is_empty() && projects.len() == missing;
    let [all, day, week] = sums.map(|(sum, any)| known_dollars(sum, any || projects.is_empty()));
    lines.push(format!(
        "TOTAL  {all} all time · {day} today · {week} last 7 days · {} tokens",
        if none_read {
            "unavailable".to_owned()
        } else {
            tokens_text(tokens)
        }
    ));
    if missing > 0 {
        lines.push(format!(
            "{} not in the total: the daemon could not read {}.",
            output::count(missing, "project is", "projects are"),
            if missing == 1 { "it" } else { "them" }
        ));
    }
    if unreported > 0 {
        lines.push(format!(
            "{} turns that reported no cost; {} unavailable amounts are not in the total.",
            output::count(unreported, "project has", "projects have"),
            if unreported == 1 { "its" } else { "their" }
        ));
    }
    lines.push("The projects of this host that the daemon lets you read, without the projects a person removed. The amounts are the reported equivalents of supervised workers, not a bill.".to_owned());
    lines.push(DAYS_NOTE.to_owned());
    Ok(lines)
}

/// What `fld cost --context` prints for the turns since `start`, or of all time: by role, the context of each turn's first and largest request, then the prompt tokens, cache reads and cache writes of the role's turns with the writes by cache lifetime. A size or a split that no turn reported is unknown, not zero.
fn context_lines(
    cost: &Response,
    start: Option<Timestamp>,
    time: &dyn Fn(Timestamp) -> String,
) -> Result<Vec<String>, RemoteError> {
    refusal(cost)?;
    let report = &cost.body;
    let range = match start {
        Some(start) => format!("since {}", time(start)),
        None => "all time".to_owned(),
    };
    let contexts = list(report, "context")?;
    let mut rows = vec![
        [
            format!("CONTEXT {range}").as_str(),
            "REPORTED",
            "FIRST",
            "MEDIAN",
            "P90",
            "PEAK",
        ]
        .map(str::to_owned)
        .to_vec(),
    ];
    for entry in contexts {
        let size = |spread: &Value, key: &str| -> Result<String, RemoteError> {
            if spread.is_null() {
                return Ok("unknown".to_owned());
            }
            Ok(tokens_text(number(spread, key)?))
        };
        rows.push(vec![
            role_name(text(entry, "role").ok_or(RemoteError::Answer)?).to_owned(),
            format!(
                "{} of {}",
                number(entry, "context_reports")?,
                turns_text(number(entry, "turns")?)
            ),
            size(&entry["first"], "median")?,
            size(&entry["peak"], "median")?,
            size(&entry["peak"], "p90")?,
            size(&entry["peak"], "max")?,
        ]);
    }
    let mut lines = headed_table(&rows, &[1, 2, 3, 4, 5]);
    if contexts.is_empty() {
        lines.push("  no turns".to_owned());
    }
    lines.push("A request's context is its input, cache read and cache write tokens. FIRST is the median of each turn's first request; MEDIAN, P90 and PEAK spread each turn's largest request, by the nearest rank. A turn of omp, or one recorded before fold measured context, reports no request.".to_owned());
    lines.push(String::new());
    let mut rows = vec![
        [
            format!("CACHE {range}").as_str(),
            "TURNS",
            "PROMPT",
            "CACHE READ",
            "CACHE WRITE",
            "READ SHARE",
            "WRITE 5M",
            "WRITE 1H",
            "SPLIT",
        ]
        .map(str::to_owned)
        .to_vec(),
    ];
    for entry in list(report, "by_role")? {
        let role = text(entry, "role").ok_or(RemoteError::Answer)?;
        let turns = number(entry, "turns")?;
        if turns == 0 {
            continue;
        }
        let mut row = vec![role_name(role).to_owned(), turns.to_string()];
        if tokens_reported(report, |row| row["role"] == role)? {
            let tokens = &entry["tokens"];
            let read = number(tokens, "cache_read")?;
            let write = number(tokens, "cache_write")?;
            let prompt = number(tokens, "input")?
                .saturating_add(read)
                .saturating_add(write);
            row.extend([
                tokens_text(prompt),
                tokens_text(read),
                tokens_text(write),
                if prompt == 0 {
                    "-".to_owned()
                } else {
                    share(read, prompt)
                },
            ]);
        } else {
            row.extend(std::iter::repeat_n("unavailable".to_owned(), 4));
        }
        let split = contexts.iter().find(|context| context["role"] == role);
        match split {
            Some(split) if number(split, "cache_reports")? > 0 => row.extend([
                tokens_text(number(split, "cache_write_5m")?),
                tokens_text(number(split, "cache_write_1h")?),
                format!(
                    "{} of {}",
                    number(split, "cache_reports")?,
                    turns_text(number(split, "turns")?)
                ),
            ]),
            _ => row.extend([
                "unknown".to_owned(),
                "unknown".to_owned(),
                format!("0 of {}", turns_text(turns)),
            ]),
        }
        rows.push(row);
    }
    let mut cache = headed_table(&rows, &[1, 2, 3, 4, 5, 6, 7]);
    if rows.len() == 1 {
        cache.push("  no turns".to_owned());
    }
    lines.extend(cache);
    lines.push("Prompt tokens add up every request of each turn: the input the cache did not hold, the cache reads and the cache writes. WRITE 5M and WRITE 1H split the cache writes of the turns that SPLIT counts by the lifetime Claude Code wrote them for.".to_owned());
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, LocalResult, NaiveDateTime, Utc};
    use clap::Parser;
    use serde_json::json;

    use super::*;

    const NOW: &str = "2026-10-21T15:30:00.000Z";

    fn utc(at: Timestamp) -> String {
        output::readable_time(at, &chrono::Utc)
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn ok(body: Value) -> Response {
        Response { status: 200, body }
    }

    fn tokens(turns: u64) -> Value {
        json!({"input": turns, "output": 10 * turns, "cache_read": 1_000 * turns, "cache_write": 100 * turns, "total": 1_111 * turns})
    }

    fn amount(cost: u64, turns: u64, workers: u64) -> Value {
        json!({"cost_micro_usd": cost, "tokens": tokens(turns), "turns": turns, "workers": workers})
    }

    fn with(mut base: Value, key: &str, value: Value) -> Value {
        base[key] = value;
        base
    }

    fn report(total: u64) -> Value {
        json!({
            "since": null,
            "total": amount(total, 12, 4),
            "first_turn_at": at("2026-10-14T08:00:00Z").as_millis(),
            "by_role": [
                with(with(amount(4_000_000, 3, 1), "role", json!("area_lead")), "x", json!(0)),
                with(amount(0, 0, 0), "role", json!("review_lead")),
                with(amount(5_000_000, 6, 2), "role", json!("task_worker")),
                with(amount(1_000_000, 3, 1), "role", json!("reviewer")),
            ],
            "by_area": [
                with(amount(9_000_000, 9, 3), "area", json!("web")),
                with(amount(1_000_000, 3, 1), "area", Value::Null),
            ],
            "by_model": [
                with(amount(10_000_000, 12, 4), "model", json!("claude-sonnet-5")),
            ],
            "workers": [
                {"name": "web-lead", "role": "area_lead", "area": "web", "state": "idle", "model": "claude-sonnet-5", "turns": 3, "cost_micro_usd": 4_000_000},
                {"name": "reviewer-1", "role": "reviewer", "area": null, "state": "stopped", "model": null, "turns": 3, "cost_micro_usd": 1_000_000},
            ],
            "tasks": [
                {"task": "T-12", "title": "Add the login form", "area": "web", "build_micro_usd": 3_000_000, "review_micro_usd": 1_000_000, "total_micro_usd": 4_000_000, "tokens": {"input": 1, "output": 2, "cache_read": 60_000, "cache_write": 3_997, "total": 64_000}, "turns": 6},
                {"task": "T-3", "title": "Fix\u{1b}[2J", "area": "web", "build_micro_usd": 1_994_999, "review_micro_usd": 0, "total_micro_usd": 1_994_999, "tokens": tokens(1), "turns": 3},
            ],
            "slots": [],
            "slot_minutes": 15,
            "measurements": [],
        })
    }

    #[test]
    fn dollars_round_to_cents_and_shares_to_whole_percents() {
        assert_eq!(dollars(0), "$0.00");
        assert_eq!(dollars(4_999), "$0.00");
        assert_eq!(dollars(5_000), "$0.01");
        assert_eq!(dollars(5_870_000), "$5.87");
        assert_eq!(dollars(1_995_000), "$2.00");
        assert_eq!(dollars(12_345_678_901), "$12345.68");
        assert_eq!(share(1, 3), "33%");
        assert_eq!(share(2, 3), "67%");
        assert_eq!(share(5, 0), "0%");
    }

    #[test]
    fn tokens_read_as_thousands_millions_billions_and_trillions() {
        assert_eq!(tokens_text(0), "0");
        assert_eq!(tokens_text(999), "999");
        assert_eq!(tokens_text(1_000), "1.0k");
        assert_eq!(tokens_text(64_546), "64.5k");
        assert_eq!(tokens_text(999_949), "999.9k");
        assert_eq!(tokens_text(999_950), "1.0M");
        assert_eq!(tokens_text(12_345_678), "12.3M");
        assert_eq!(tokens_text(999_949_999), "999.9M");
        assert_eq!(tokens_text(999_950_000), "1.00B");
        assert_eq!(tokens_text(2_015_700_000), "2.02B");
        assert_eq!(tokens_text(2_014_900_000), "2.01B");
        assert_eq!(tokens_text(999_994_999_999), "999.99B");
        assert_eq!(tokens_text(999_995_000_000), "1.00T");
        assert_eq!(tokens_text(1_250_000_000_000), "1.25T");
        assert_eq!(tokens_text(12_345_000_000_000), "12.35T");
        assert_eq!(tokens_text(u64::MAX), "18446744.07T");
    }

    fn east(hours: i32) -> FixedOffset {
        FixedOffset::east_opt(hours * 3600).unwrap()
    }

    #[test]
    fn days_start_at_local_midnight_and_hours_and_times_are_exact() {
        let now = at(NOW);
        let dhaka = east(6);
        assert_eq!(
            since("today", now, &dhaka).unwrap(),
            at("2026-10-20T18:00:00Z")
        );
        assert_eq!(
            since("1d", now, &dhaka).unwrap(),
            at("2026-10-20T18:00:00Z")
        );
        assert_eq!(
            since("7d", now, &dhaka).unwrap(),
            at("2026-10-14T18:00:00Z")
        );
        assert_eq!(
            since("2026-10-01", now, &dhaka).unwrap(),
            at("2026-09-30T18:00:00Z")
        );
        let west = east(-9);
        assert_eq!(
            since("today", now, &west).unwrap(),
            at("2026-10-21T09:00:00Z")
        );
        assert_eq!(since("7d", now, &west).unwrap(), at("2026-10-15T09:00:00Z"));
        assert_eq!(
            since("2026-10-01", now, &west).unwrap(),
            at("2026-10-01T09:00:00Z")
        );
        assert_eq!(
            since("today", now, &Utc).unwrap(),
            at("2026-10-21T00:00:00Z")
        );
        for zone in [dhaka, west, east(0)] {
            assert_eq!(
                since("12h", now, &zone).unwrap(),
                at("2026-10-21T03:30:00Z")
            );
            assert_eq!(
                since("2026-10-20T10:00:00+06:00", now, &zone).unwrap(),
                at("2026-10-20T04:00:00Z")
            );
        }
        for wrong in ["0d", "yesterday", "-3h", "2026-13-01", "7 d", ""] {
            let Err(RemoteError::Fold(error)) = since(wrong, now, &dhaka) else {
                panic!("{wrong} is not a time");
            };
            assert_eq!(error.code(), "invalid_request");
        }
    }

    #[test]
    fn the_local_day_is_the_one_the_terminal_is_in_across_the_utc_day_boundary() {
        let late = at("2026-10-21T20:00:00Z");
        assert_eq!(
            since("today", late, &east(6)).unwrap(),
            at("2026-10-21T18:00:00Z")
        );
        assert_eq!(
            days_ago(late, 6, &east(6)).unwrap(),
            at("2026-10-15T18:00:00Z")
        );
        let early = at("2026-10-21T03:00:00Z");
        assert_eq!(
            since("today", early, &east(-5)).unwrap(),
            at("2026-10-20T05:00:00Z")
        );
        assert_eq!(
            days_ago(early, 6, &east(-5)).unwrap(),
            at("2026-10-14T05:00:00Z")
        );
    }

    /// A zone whose clock moves from `before` to `after` at the instant `change`. It gives a repeated local time with its later instant first, as `chrono::Local` does.
    #[derive(Clone, Copy)]
    struct Shifting {
        change: Timestamp,
        before: FixedOffset,
        after: FixedOffset,
    }

    impl TimeZone for Shifting {
        type Offset = FixedOffset;

        fn from_offset(offset: &FixedOffset) -> Self {
            Self {
                change: Timestamp::EPOCH,
                before: *offset,
                after: *offset,
            }
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<FixedOffset> {
            self.offset_from_local_datetime(&local.and_hms_opt(0, 0, 0).unwrap())
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let instant = |offset: FixedOffset| (*local - offset).and_utc().timestamp_millis();
            let change = self.change.as_millis();
            match (instant(self.before) < change, instant(self.after) >= change) {
                (true, true) => LocalResult::Ambiguous(self.after, self.before),
                (true, false) => LocalResult::Single(self.before),
                (false, true) => LocalResult::Single(self.after),
                (false, false) => LocalResult::None,
            }
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if utc.and_utc().timestamp_millis() < self.change.as_millis() {
                self.before
            } else {
                self.after
            }
        }
    }

    #[test]
    fn a_clock_change_at_midnight_starts_the_day_at_its_first_instant() {
        let skipped = Shifting {
            change: at("2026-09-06T04:00:00Z"),
            before: east(-4),
            after: east(-3),
        };
        let date = NaiveDate::from_ymd_opt(2026, 9, 6).unwrap();
        assert_eq!(
            day_start(date, &skipped).unwrap(),
            at("2026-09-06T04:00:00Z")
        );
        let noon = at("2026-09-06T15:00:00Z");
        assert_eq!(
            since("today", noon, &skipped).unwrap(),
            at("2026-09-06T04:00:00Z")
        );
        assert_eq!(
            since("2026-09-06", noon, &skipped).unwrap(),
            at("2026-09-06T04:00:00Z")
        );
        assert_eq!(
            since("2d", noon, &skipped).unwrap(),
            at("2026-09-05T04:00:00Z")
        );

        let half_past = Shifting {
            change: at("2026-09-06T03:30:00Z"),
            before: east(-4),
            after: east(-3),
        };
        assert_eq!(
            day_start(date, &half_past).unwrap(),
            at("2026-09-06T03:30:00Z")
        );

        let repeated = Shifting {
            change: at("2026-04-05T04:00:00Z"),
            before: east(-3),
            after: east(-4),
        };
        let date = NaiveDate::from_ymd_opt(2026, 4, 5).unwrap();
        assert_eq!(
            day_start(date, &repeated).unwrap(),
            at("2026-04-05T03:00:00Z")
        );
        let noon = at("2026-04-05T16:00:00Z");
        assert_eq!(
            since("today", noon, &repeated).unwrap(),
            at("2026-04-05T03:00:00Z")
        );
        assert_eq!(
            since("2d", noon, &repeated).unwrap(),
            at("2026-04-04T03:00:00Z")
        );
        assert_eq!(
            since("2026-04-06", noon, &repeated).unwrap(),
            at("2026-04-06T04:00:00Z")
        );
    }

    #[test]
    fn the_summary_names_the_three_totals_the_splits_the_top_tasks_and_the_main_agent() {
        let lines = summary_lines(
            &ok(report(10_000_000)),
            &ok(with(report(0), "total", amount(1_200_000, 1, 1))),
            &ok(with(report(0), "total", amount(5_670_000, 4, 2))),
            None,
            false,
            &utc,
        )
        .unwrap();
        assert_eq!(
            lines,
            [
                "COST  $10.00 all time · $1.20 today · $5.67 last 7 days",
                "since 14 Oct 2026, 08:00 · 4 workers · 12 turns",
                "TOKENS  13.3k · 12.0k cache read · 1.2k cache write · 120 output · 12 input",
                "",
                "BY ROLE",
                "  Area leads     $4.00   40%   3.3k tokens   1 worker",
                "  Review lead    $0.00    0%      0 tokens   0 workers",
                "  Task workers   $5.00   50%   6.7k tokens   2 workers",
                "  Reviewers      $1.00   10%   3.3k tokens   1 worker",
                "",
                "BY AREA",
                "  web                   $9.00   90%",
                "  Reviews (all areas)   $1.00   10%",
                "",
                "TOP TASKS                   BUILD   REVIEW   TOTAL   TOKENS",
                "  T-12 Add the login form   $3.00    $1.00   $4.00    64.0k",
                "  T-3 Fix\\u{1b}[2J          $1.99        -   $1.99     1.1k",
                "",
                MAIN_NOTE,
                DAYS_NOTE,
            ]
        );
    }

    #[test]
    fn a_range_prints_its_own_total_and_one_split_in_full() {
        let start = at("2026-10-20T00:00:00Z");
        let lines = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Worker),
            false,
            &utc,
        )
        .unwrap();
        assert_eq!(
            lines,
            [
                "COST  $10.00 since 20 Oct 2026, 00:00",
                "since 14 Oct 2026, 08:00 · 4 workers · 12 turns",
                "TOKENS  13.3k · 12.0k cache read · 1.2k cache write · 120 output · 12 input",
                "",
                "WORKER         ROLE        AREA   MODEL             TURNS    COST",
                "  web-lead     area lead   web    claude-sonnet-5       3   $4.00",
                "  reviewer-1   reviewer    -      -                     3   $1.00",
                "Stopped, restarted and failed workers keep their turns.",
                "",
                MAIN_NOTE,
            ]
        );
        let model = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Model),
            false,
            &utc,
        )
        .unwrap();
        assert_eq!(model[5], "  claude-sonnet-5   12 turns   $10.00   100%");
        let area = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Area),
            false,
            &utc,
        )
        .unwrap();
        assert_eq!(area[4], "BY AREA");
        let role = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Role),
            false,
            &utc,
        )
        .unwrap();
        assert_eq!(role[4], "BY ROLE");
        let tasks = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Task),
            false,
            &utc,
        )
        .unwrap();
        assert!(tasks[4].starts_with("TASKS"));
    }

    #[test]
    fn an_empty_range_says_so_and_a_long_task_list_names_the_rest() {
        let mut empty = report(0);
        empty["first_turn_at"] = Value::Null;
        empty["total"] = amount(0, 0, 0);
        for key in ["by_area", "by_model", "workers", "tasks"] {
            empty[key] = json!([]);
        }
        let start = at(NOW);
        let lines = range_lines(&ok(empty.clone()), start, None, false, &utc).unwrap();
        assert_eq!(lines[1], "0 workers · 0 turns");
        assert!(lines.contains(&"  no turns".to_owned()));
        assert!(lines.contains(&"  no task has a turn yet".to_owned()));
        let workers =
            range_lines(&ok(empty.clone()), start, Some(Split::Worker), false, &utc).unwrap();
        assert!(workers.contains(&"  no turns".to_owned()));
        let models = range_lines(&ok(empty), start, Some(Split::Model), false, &utc).unwrap();
        assert!(models.contains(&"  no turns".to_owned()));

        let task = json!({"task": "T-1", "title": "t", "area": null, "build_micro_usd": 1, "review_micro_usd": 0, "total_micro_usd": 1, "tokens": tokens(1), "turns": 1});
        let many = with(report(1), "tasks", json!(vec![task; TOP_TASKS + 2]));
        let lines = summary_lines(
            &ok(many.clone()),
            &ok(many.clone()),
            &ok(many),
            None,
            false,
            &utc,
        )
        .unwrap();
        assert!(lines.contains(&"  2 more; fld cost --by task lists every task".to_owned()));
    }

    #[test]
    fn a_task_prints_its_parts_and_what_each_worker_did() {
        let body = json!({
            "task": "T-12", "build_micro_usd": 1_200_000, "review_micro_usd": 300_000,
            "total_micro_usd": 1_500_000, "turns": 12, "measurements": [],
            "workers": [
                {"name": "web-worker", "role": "task_worker", "part": "build", "model": "claude-sonnet-5", "proposals": [], "turns": 8, "cost_micro_usd": 1_200_000},
                {"name": "reviewer-1", "role": "reviewer", "part": "review", "model": null, "proposals": ["P-3", "P-4"], "turns": 3, "cost_micro_usd": 250_000},
                {"name": "reviewer-2", "role": "reviewer", "part": "review", "model": "opus", "proposals": [], "turns": 1, "cost_micro_usd": 50_000},
            ],
        });
        assert_eq!(
            task_lines(&ok(body.clone()), false).unwrap(),
            [
                "T-12  $1.50  build $1.20 · review $0.30 · 12 turns",
                "  web-worker   task worker · claude-sonnet-5 · 8 turns · build           $1.20",
                "  reviewer-1   reviewer · unknown model · 3 turns · review of P-3, P-4   $0.25",
                "  reviewer-2   reviewer · opus · 1 turn · review                         $0.05",
                "",
                MAIN_NOTE,
            ]
        );
        let none = with(body.clone(), "workers", json!([]));
        assert_eq!(
            task_lines(&ok(none), false).unwrap()[1],
            "  no worker has worked on it yet"
        );
        let strange = with(
            body,
            "workers",
            json!([{"name": "x", "role": "reviewer", "part": "lead", "proposals": [], "turns": 1, "cost_micro_usd": 1}]),
        );
        assert!(matches!(
            task_lines(&ok(strange), false),
            Err(RemoteError::Answer)
        ));
    }

    #[test]
    fn a_refusal_or_a_strange_answer_is_an_error_and_json_is_the_answer() {
        let refused = Response {
            status: 404,
            body: json!({"error": {"code": "task_not_found", "message": "T-9 does not exist"}}),
        };
        assert!(matches!(
            task_lines(&refused, false),
            Err(RemoteError::Refused { code, .. }) if code == "task_not_found"
        ));
        assert!(matches!(
            json_lines(&refused),
            Err(RemoteError::Refused { .. })
        ));
        assert!(matches!(
            summary_lines(
                &ok(json!({})),
                &ok(json!({})),
                &ok(json!({})),
                None,
                false,
                &utc
            ),
            Err(RemoteError::Answer)
        ));
        assert_eq!(
            json_lines(&ok(json!({"total": 1}))).unwrap(),
            ["{\n  \"total\": 1\n}"]
        );
    }

    #[test]
    fn a_supervised_main_is_counted_so_no_note_leaves_it_out() {
        let note = MAIN_NOTE.to_owned();
        let summary = |supervised| {
            summary_lines(
                &ok(report(10_000_000)),
                &ok(report(0)),
                &ok(report(0)),
                None,
                supervised,
                &utc,
            )
            .unwrap()
        };
        assert!(summary(false).contains(&note));
        let counted = summary(true);
        assert!(!counted.contains(&note));
        assert_eq!(counted.last().map(String::as_str), Some(DAYS_NOTE));
        let start = at("2026-10-20T00:00:00Z");
        let range = range_lines(
            &ok(report(10_000_000)),
            start,
            Some(Split::Model),
            true,
            &utc,
        )
        .unwrap();
        assert!(range.contains(&"  claude-sonnet-5   12 turns   $10.00   100%".to_owned()));
        assert!(
            range
                .last()
                .is_some_and(|line| line.starts_with("Requested is the model")),
            "no main note ends a supervised main's range: {range:?}"
        );
        let task = json!({
            "task": "T-12", "build_micro_usd": 1, "review_micro_usd": 0,
            "total_micro_usd": 1, "turns": 1, "workers": [], "measurements": [],
        });
        assert_eq!(
            task_lines(&ok(task.clone()), false).unwrap().last(),
            Some(&note)
        );
        assert_eq!(
            task_lines(&ok(task), true).unwrap(),
            [
                "T-12  $0.00  build $0.00 · review $0.00 · 1 turn",
                "  no worker has worked on it yet"
            ]
        );

        assert!(main_supervised(&ok(json!({"main_supervised": true}))).unwrap());
        assert!(!main_supervised(&ok(json!({"main_supervised": false}))).unwrap());
        assert!(matches!(
            main_supervised(&ok(json!({}))),
            Err(RemoteError::Answer)
        ));
        let refused = Response {
            status: 404,
            body: json!({"error": {"code": "project_not_found", "message": "no project"}}),
        };
        assert!(matches!(
            main_supervised(&refused),
            Err(RemoteError::Refused { .. })
        ));
    }

    fn helper(status: &str, calls: u64, models: Value, cost: Value) -> Value {
        let measured = status == "measured";
        json!({
            "status": status, "reports": if measured { 1 } else { 0 }, "calls": calls,
            "tokens": if measured { tokens(calls) } else { Value::Null },
            "models": if measured { models } else { Value::Null },
            "cost_micro_usd": if measured { cost } else { Value::Null },
        })
    }

    fn measurement(runtime: Value, model: Value, phase: &str, cost: u64, advisor: Value) -> Value {
        json!({
            "runtime": runtime, "model": model, "phase": phase, "turns": 1, "interrupted": 0,
            "cost_micro_usd": cost, "cost_reports": 1, "token_reports": 1,
            "advisor": advisor, "subagent": helper("unavailable", 0, Value::Null, Value::Null),
        })
    }

    fn split(changes: u64, checks: u64, both: u64, unknown: u64) -> Value {
        json!({"changes": amount(changes, 1, 1), "checks": amount(checks, 1, 1), "both": amount(both, 1, 1), "unknown": amount(unknown, 1, 1)})
    }

    fn kinds(initial: u64, revision: u64, conflict_only: u64, unknown: u64) -> Value {
        json!({"initial": amount(initial, 1, 1), "revision": amount(revision, 1, 1), "conflict_only": amount(conflict_only, 1, 1), "unknown": amount(unknown, 1, 1)})
    }

    /// [`report`] with its attribution, rework and measurements: G-7 owns $6 over two milestones, $3 is shared and $1 has no owner.
    fn attributed() -> Value {
        let opus = json!([{"model": "claude-opus-5-5", "calls": 2, "tokens": null}]);
        let mut body = report(10_000_000);
        body["attribution"] = json!({
            "owned": [
                {"goal": "G-7", "goal_version": 1, "milestone": "MS-2", "amount": amount(4_000_000, 4, 1)},
                {"goal": "G-7", "goal_version": 2, "milestone": "MS-3", "amount": amount(2_000_000, 2, 1)},
            ],
            "shared": amount(3_000_000, 3, 1),
            "unattributed": amount(1_000_000, 1, 1),
        });
        body["rework"] = json!({
            "build": amount(3_000_000, 3, 1),
            "rework": split(1_000_000, 500_000, 0, 500_000),
            "review": kinds(1_000_000, 500_000, 500_000, 0),
            "reviewer_fix_versions": 1,
            "tasks": [],
        });
        body["measurements"] = json!([
            measurement(
                json!("claude"),
                json!("claude-sonnet-5"),
                "build",
                3_000_000,
                helper("measured", 2, opus.clone(), json!(400_000))
            ),
            measurement(
                json!("claude"),
                json!("claude-sonnet-5"),
                "rework",
                2_000_000,
                helper("measured", 0, json!([]), json!(0))
            ),
            measurement(
                json!("omp"),
                json!("openai-codex/gpt-6.3-astra"),
                "review",
                2_000_000,
                helper("not_applicable", 0, Value::Null, Value::Null)
            ),
            measurement(
                json!("claude"),
                json!("claude-haiku-5-5"),
                "shared",
                3_000_000,
                helper("measured", 1, json!(null), json!(null))
            ),
            measurement(
                Value::Null,
                Value::Null,
                "unknown",
                0,
                helper("unavailable", 0, Value::Null, Value::Null)
            ),
        ]);
        body
    }

    #[test]
    fn the_goal_and_milestone_splits_add_up_with_shared_and_unattributed_work() {
        let body = attributed();
        assert_eq!(
            by_goal(&body).unwrap(),
            [
                "BY GOAL",
                "  G-7                               $6.00   60%",
                "  Shared (leads, main, batches)     $3.00   30%",
                "  Unattributed (no recorded goal)   $1.00   10%",
                "goals $6.00 + shared $3.00 + unattributed $1.00 = $10.00",
            ]
        );
        assert_eq!(
            by_milestone(&body).unwrap()[1..3],
            [
                "  G-7 v1 · MS-2                     4 turns   $4.00   40%",
                "  G-7 v2 · MS-3                     2 turns   $2.00   20%",
            ]
        );
    }

    #[test]
    fn the_phase_split_names_each_rework_cause_and_review_kind() {
        let lines = by_phase(&attributed()).unwrap();
        assert_eq!(
            lines,
            [
                "BY PHASE",
                "  Build                             $3.00   30%",
                "  Rework                            $2.00   20%",
                "    review asked for changes        $1.00   10%",
                "    checks failed                   $0.50    5%",
                "    changes and checks              $0.00    0%",
                "    cause not recorded              $0.50    5%",
                "  Review                            $2.00   20%",
                "    first version                   $1.00   10%",
                "    later version                   $0.50    5%",
                "    conflict only                   $0.50    5%",
                "    version not recorded            $0.00    0%",
                "  Shared                            $3.00   30%",
                "    coordination (leads, main)      $0.00    0%",
                "    workers with several subjects   $3.00   30%",
                "  Unknown phase                     $0.00    0%",
                "Reviewer fixes made 1 version.",
            ]
        );
    }

    #[test]
    fn the_connections_name_each_projects_share_and_the_projects_not_counted() {
        let body = json!({
            "since": null,
            "connections": [
                {"account": "work-a", "account_added_at": 1_790_000_000_000_i64, "runtime": "claude", "provider": "anthropic",
                 "cost_micro_usd": 700_000, "cost_reported": true, "tokens": tokens(3), "turns": 3, "workers": 2,
                 "projects": [
                    {"slug": "beta", "name": "Beta", "cost_micro_usd": 700_000, "cost_reported": true, "tokens": tokens(1), "turns": 1, "workers": 1},
                    {"slug": "demo", "name": "Demo", "cost_micro_usd": 0, "cost_reported": false, "tokens": tokens(2), "turns": 2, "workers": 1},
                 ]},
                {"account": "default", "account_added_at": null, "runtime": "omp", "provider": "openai-codex",
                 "cost_micro_usd": 0, "cost_reported": false, "tokens": tokens(1), "turns": 1, "workers": 1,
                 "projects": [{"slug": "demo", "name": "Demo", "cost_micro_usd": 0, "cost_reported": false, "tokens": tokens(1), "turns": 1, "workers": 1}]},
            ],
            "not_counted": ["gamma"],
        });
        assert_eq!(
            connection_lines(&ok(body)).unwrap(),
            [
                "BY CONNECTION",
                "  work-a (added 2026-09-21 14:13 UTC) · Claude Code   3 turns         $0.70",
                "    beta                                              1 turn          $0.70",
                "    demo                                              2 turns   unavailable",
                "  default · omp on openai-codex                       1 turn    unavailable",
                "    demo                                              1 turn    unavailable",
                "2 project shares have turns that reported no cost; a connection's amount leaves them out.",
                "Not counted, because the daemon has them not open or could not read them: gamma.",
            ]
        );
        let empty = json!({"since": null, "connections": [], "not_counted": []});
        assert_eq!(
            connection_lines(&ok(empty)).unwrap(),
            ["BY CONNECTION", "  no turns"]
        );
    }

    #[test]
    fn the_account_split_names_the_login_that_ran_the_turns() {
        let mut body = attributed();
        let logins = [
            (
                json!("work-a"),
                json!(1_790_000_000_000_i64),
                json!("anthropic"),
            ),
            (json!("default"), Value::Null, json!("anthropic")),
            (
                json!("work-a"),
                json!(1_790_000_000_000_i64),
                json!("openai-codex"),
            ),
            (
                json!("work-a"),
                json!(1_790_086_400_000_i64),
                json!("anthropic"),
            ),
            (Value::Null, Value::Null, Value::Null),
        ];
        for (row, (account, added, provider)) in logins.into_iter().enumerate() {
            body["measurements"][row]["account"] = account;
            body["measurements"][row]["account_added_at"] = added;
            body["measurements"][row]["provider"] = provider;
        }
        let lines = by_account(&body).unwrap();
        assert_eq!(lines[0], "BY ACCOUNT");
        let labels: Vec<&str> = lines[1..]
            .iter()
            .map(|line| line.split("   ").next().unwrap().trim())
            .collect();
        assert_eq!(
            labels,
            [
                "work-a (added 2026-09-21 14:13 UTC) · Claude Code",
                "work-a (added 2026-09-22 14:13 UTC) · Claude Code",
                "default · Claude Code",
                "work-a (added 2026-09-21 14:13 UTC) · omp on openai-codex",
                "No recorded login",
            ]
        );
    }

    #[test]
    fn the_runtime_and_advisor_splits_keep_unknown_apart_from_zero() {
        let body = attributed();
        assert_eq!(
            by_runtime(&body).unwrap(),
            [
                "BY RUNTIME",
                "  Claude Code       3 turns   $8.00   80%   cost reports 3 of 3",
                "  omp               1 turn    $2.00   20%   cost reports 1 of 1",
                "  Unknown runtime   1 turn    $0.00    0%   cost reports 1 of 1",
            ]
        );
        let mut unreported = body.clone();
        unreported["measurements"][4]["cost_reports"] = json!(0);
        unreported["measurements"][4]["cost_micro_usd"] = Value::Null;
        let lines = by_runtime(&unreported).unwrap();
        let unknown: Vec<&str> = lines[3].split_whitespace().collect();
        assert_eq!(
            unknown,
            [
                "Unknown",
                "runtime",
                "1",
                "turn",
                "unavailable",
                "-",
                "cost",
                "reports",
                "0",
                "of",
                "1"
            ],
            "a runtime without a cost report is unknown, never $0"
        );
        assert_eq!(
            by_advisor(&body).unwrap(),
            [
                "CALLER               ADVISOR              CONSULTATIONS   TOKENS        OWN COST   REPORTS",
                "  claude-haiku-5-5   unknown                          1     1.1k   not separable   1 of 1",
                "  claude-sonnet-5    claude-opus-5-5 ×2               2     2.2k           $0.40   2 of 2",
                "The advisor's cost is part of its caller's turns; it never adds to the totals.",
            ]
        );
        let mut no_calls = body.clone();
        for row in no_calls["measurements"].as_array_mut().unwrap() {
            row["advisor"] = helper("measured", 0, json!([]), json!(0));
        }
        assert_eq!(
            by_advisor(&no_calls).unwrap(),
            ["  no stored turn made an advisor call"]
        );
    }

    #[test]
    fn a_goal_prints_its_parts_its_rework_share_and_its_task_work_without_an_owner() {
        let body = json!({
            "goal": "G-7",
            "total": amount(7_000_000, 7, 2),
            "owned_total": amount(6_000_000, 6, 2),
            "unattributed_total": amount(1_000_000, 1, 1),
            "owned": [
                {"goal_version": 1, "milestone": "MS-2", "phase": "build", "amount": amount(4_000_000, 4, 1)},
                {"goal_version": 1, "milestone": "MS-2", "phase": "rework", "amount": amount(2_000_000, 2, 1)},
            ],
            "unattributed": [{"task": "T-3", "title": "Fix\u{1b}[2J", "amount": amount(1_000_000, 1, 1)}],
            "rework": {
                "build": amount(4_000_000, 4, 1),
                "rework": split(1_400_000, 600_000, 0, 0),
                "review": kinds(0, 0, 0, 0),
                "reviewer_fix_versions": 0,
                "tasks": [],
            },
            "measurements": [
                {"turns": 6, "interrupted": 1, "cost_reports": 6, "token_reports": 5},
                {"turns": 1, "interrupted": 0, "cost_reports": 0, "token_reports": 0},
            ],
            "first_turn_at": at("2026-10-14T08:00:00Z").as_millis(),
            "last_turn_at": at("2026-10-14T11:20:30Z").as_millis(),
        });
        let progress = ok(
            json!({"goal": "G-7", "version": 1, "required": 2, "verified": 1, "achieved_at": null}),
        );
        assert_eq!(
            goal_lines(&ok(body.clone()), &progress, &utc).unwrap(),
            [
                "G-7  $7.00  owned $6.00 · unattributed $1.00 · 7 turns",
                "Cost reports: 6 of 8 · Token reports: 5 of 7",
                "Verified criteria of v1: 1 of 2 required",
                "Elapsed: 3 h 20 min from the end of the first turn to the end of the latest",
                "",
                "MILESTONE     PHASE    TURNS    COST",
                "  v1 · MS-2   build        4   $4.00",
                "  v1 · MS-2   rework       2   $2.00",
                "",
                "REWORK  $2.00 (29% of the goal) · review asked for changes $1.40 · checks failed $0.60 · changes and checks $0.00 · cause not recorded $0.00",
                "REVIEW  $0.00 · first version $0.00 · later version $0.00 · conflict only $0.00 · version not recorded $0.00 · reviewer fixes made 0 versions",
                "",
                "UNATTRIBUTED  the goal's tasks with no recorded owner",
                "  T-3 Fix\\u{1b}[2J   $1.00",
                "",
                "Shared work of leads, the main agent and batches is in no goal.",
            ]
        );
        let unreported = json!({
            "goal": "G-7",
            "total": amount(0, 1, 1),
            "owned_total": amount(0, 1, 1),
            "unattributed_total": amount(0, 0, 0),
            "owned": [{"goal_version": 1, "milestone": "MS-2", "phase": "build", "amount": amount(0, 1, 1)}],
            "unattributed": [],
            "rework": {
                "build": amount(0, 1, 1),
                "rework": split(0, 0, 0, 0),
                "review": kinds(0, 0, 0, 0),
                "reviewer_fix_versions": 0,
                "tasks": [],
            },
            "measurements": [{"turns": 0, "interrupted": 1, "cost_reports": 0, "token_reports": 0}],
        });
        let refused = Response {
            status: 404,
            body: json!({"error": {"code": "not_found", "message": "no goal G-9"}}),
        };
        let lines = goal_lines(&ok(unreported), &refused, &utc).unwrap();
        assert_eq!(
            lines[..4],
            [
                "G-7  unavailable  owned unavailable · unattributed unavailable · 1 turn",
                "Cost reports: 0 of 1 · Token reports: 0 of 0",
                "Verified criteria: unavailable",
                "Elapsed: no turn yet",
            ],
            "a turn without a cost report is unknown, never $0"
        );
        assert!(
            lines[8].starts_with("REWORK  unavailable (- of the goal)"),
            "{lines:?}"
        );
        assert!(matches!(
            goal_lines(&refused, &progress, &utc),
            Err(RemoteError::Refused { code, .. }) if code == "not_found"
        ));

        let achieved = ok(
            json!({"goal": "G-7", "version": 2, "required": 2, "verified": 2,
            "achieved_at": at("2026-10-16T10:05:00Z").as_millis()}),
        );
        assert_eq!(
            goal_lines(&ok(body), &achieved, &utc).unwrap()[2..4],
            [
                "Verified criteria of v2: 2 of 2 required · achieved 16 Oct 2026, 10:05",
                "Elapsed: 2 d 2 h from the end of the first turn to the achievement",
            ]
        );
    }

    #[test]
    fn spans_read_in_minutes_hours_or_days() {
        assert_eq!(span_text(-5), "under 1 min");
        assert_eq!(span_text(59_999), "under 1 min");
        assert_eq!(span_text(45 * 60_000), "45 min");
        assert_eq!(span_text(60 * 60_000), "1 h 0 min");
        assert_eq!(span_text((23 * 60 + 59) * 60_000), "23 h 59 min");
        assert_eq!(span_text((49 * 60 + 30) * 60_000), "2 d 1 h");
    }

    #[test]
    fn the_model_split_pairs_each_requested_model_with_the_reported_one() {
        let mut body = attributed();
        let rows = body["measurements"].as_array_mut().unwrap();
        rows[0]["launch_model"] = json!("claude-sonnet-5");
        rows[1]["launch_model"] = json!("sonnet");
        rows[2]["launch_model"] = json!("openai-codex/gpt-6.3-astra");
        rows[3]["launch_model"] = json!("claude-haiku-5-5-20261001");
        let lines = by_model(&body).unwrap();
        let at = lines
            .iter()
            .position(|line| line.starts_with("REQUESTED"))
            .unwrap();
        assert_eq!(
            lines[at..],
            [
                "REQUESTED                      REPORTED                     TURNS    COST   SHARE   MATCH",
                "  claude-sonnet-5              claude-sonnet-5                  1   $3.00     30%   same",
                "  sonnet                       claude-sonnet-5                  1   $2.00     20%   differs",
                "  openai-codex/gpt-6.3-astra   openai-codex/gpt-6.3-astra       1   $2.00     20%   same",
                "  claude-haiku-5-5-20261001    claude-haiku-5-5                 1   $3.00     30%   same",
                "  not recorded                 unknown                          1   $0.00      0%   -",
                "Requested is the model a launch passed; not recorded is a launch fold has no record of or that left the model to Claude Code. An alias that the runtime resolved, such as sonnet, differs by name.",
            ]
        );
    }

    #[derive(Parser)]
    struct Cost {
        #[command(flatten)]
        args: CostArgs,
    }

    #[test]
    fn the_task_option_stands_alone() {
        let parsed = Cost::try_parse_from(["fld", "--by", "worker", "--since", "7d"])
            .unwrap()
            .args;
        assert_eq!(parsed.by, Some(Split::Worker));
        assert_eq!(parsed.since.as_deref(), Some("7d"));
        assert!(Cost::try_parse_from(["fld", "--task", "T-1", "--since", "7d"]).is_err());
        assert!(Cost::try_parse_from(["fld", "--by", "label"]).is_err());
        let json = Cost::try_parse_from(["fld", "--task", "T-1", "--json"])
            .unwrap()
            .args;
        assert!(json.json);
        let goal = Cost::try_parse_from(["fld", "--goal", "G-7", "--json"])
            .unwrap()
            .args;
        assert_eq!(goal.goal.as_deref(), Some("G-7"));
        for option in [["--task", "T-1"], ["--by", "goal"], ["--since", "7d"]] {
            assert!(Cost::try_parse_from(["fld", "--goal", "G-7", option[0], option[1]]).is_err());
        }
        let advisor = Cost::try_parse_from(["fld", "--by", "advisor"])
            .unwrap()
            .args;
        assert_eq!(advisor.by, Some(Split::Advisor));
        let alias = Cost::try_parse_from(["fld", "--advisors", "--since", "7d"])
            .unwrap()
            .args;
        assert!(alias.advisors);
        for refused in [
            &["fld", "--advisors", "--by", "model"][..],
            &["fld", "--advisors", "--task", "T-1"],
            &["fld", "--context", "--json"],
            &["fld", "--context", "--by", "role"],
            &["fld", "--projects", "--project", "."],
            &["fld", "--projects", "--since", "7d"],
            &["fld", "--projects", "--context"],
        ] {
            assert!(Cost::try_parse_from(refused).is_err(), "{refused:?}");
        }
        let context = Cost::try_parse_from(["fld", "--context", "--since", "today"])
            .unwrap()
            .args;
        assert!(context.context);
        let projects = Cost::try_parse_from(["fld", "--projects", "--json"])
            .unwrap()
            .args;
        assert!(projects.projects && projects.json);
    }

    /// A measurement of `turns` turns, none of which reported a cost, of `goal` when given.
    fn unreported(phase: &str, goal: Option<(&str, u64, &str)>, turns: u64) -> Value {
        let mut row = json!({
            "role": "task_worker", "phase": phase, "turns": turns, "interrupted": 0,
            "cost_micro_usd": null, "cost_reports": 0, "token_reports": 0,
            "goal": null, "goal_version": null, "milestone": null,
            "rework_cause": null, "review_kind": null,
        });
        if let Some((goal, version, milestone)) = goal {
            row["goal"] = json!(goal);
            row["goal_version"] = json!(version);
            row["milestone"] = json!(milestone);
        }
        row
    }

    #[test]
    fn the_tokens_line_counts_the_model_calls_of_the_turns_that_reported_them() {
        let mut body = report(0);
        let row = |turns: u64, calls: Value, reports: u64| json!({"turns": turns, "token_reports": turns, "model_calls": calls, "call_reports": reports});
        body["measurements"] = json!([row(3, json!(7), 3), row(2, json!(5), 2)]);
        assert_eq!(
            tokens_line(&body).unwrap(),
            "TOKENS  13.3k · 12.0k cache read · 1.2k cache write · 120 output · 12 input · 12 model calls"
        );
        body["measurements"] = json!([row(3, json!(1), 1), row(2, Value::Null, 0)]);
        assert!(
            tokens_line(&body)
                .unwrap()
                .ends_with(" · 12 input · 1 model call in 1 of 5 turns")
        );
        body["measurements"] = json!([row(2, Value::Null, 0)]);
        assert!(tokens_line(&body).unwrap().ends_with(" · 12 input"));
    }

    #[test]
    fn an_amount_whose_turns_reported_no_cost_is_unavailable_not_zero() {
        let mut empty = report(0);
        empty["total"] = amount(0, 2, 1);
        empty["measurements"] = json!([unreported("build", None, 2)]);
        let start = at("2026-10-20T00:00:00Z");
        let range = range_lines(&ok(empty.clone()), start, Some(Split::Role), true, &utc).unwrap();
        assert_eq!(range[0], "COST  unavailable since 20 Oct 2026, 00:00");
        assert_eq!(range[2], "TOKENS  unavailable: no turn reported its usage");
        let summary = summary_lines(
            &ok(empty.clone()),
            &ok(empty.clone()),
            &ok(report(1_200_000)),
            None,
            true,
            &utc,
        )
        .unwrap();
        assert_eq!(
            summary[0],
            "COST  unavailable all time · unavailable today · $1.20 last 7 days"
        );

        let mut body = attributed();
        body["measurements"] = json!([
            unreported("build", Some(("G-7", 1, "MS-2")), 4),
            unreported("rework", Some(("G-7", 2, "MS-3")), 2),
            unreported("shared", None, 3),
        ]);
        body["measurements"][1]["cost_reports"] = json!(2);
        body["measurements"][1]["cost_micro_usd"] = json!(2_000_000);
        body["measurements"][1]["rework_cause"] = json!("changes");
        assert_eq!(
            by_goal(&body).unwrap(),
            [
                "BY GOAL",
                "  G-7                                     $6.00   60%",
                "  Shared (leads, main, batches)     unavailable     -",
                "  Unattributed (no recorded goal)         $1.00   10%",
                "goals $6.00 + shared unavailable + unattributed $1.00 = $10.00",
            ],
            "one reported turn makes the goal's amount known"
        );
        assert_eq!(
            by_milestone(&body).unwrap()[1..3],
            [
                "  G-7 v1 · MS-2                     4 turns   unavailable     -",
                "  G-7 v2 · MS-3                     2 turns         $2.00   20%",
            ]
        );
        let phases = by_phase(&body).unwrap();
        assert_eq!(
            phases[1],
            "  Build                             unavailable     -"
        );
        assert_eq!(
            phases[2],
            "  Rework                                  $2.00   20%"
        );
        assert_eq!(
            phases[3],
            "    review asked for changes              $1.00   10%"
        );
        assert_eq!(
            phases[12..15],
            [
                "  Shared                            unavailable     -",
                "    coordination (leads, main)            $0.00    0%",
                "    workers with several subjects   unavailable     -",
            ]
        );
    }

    /// A measurement of two turns of `worker`, which reported a cost when `reports` is nonzero.
    fn measured(
        worker: &str,
        role: &str,
        area: Value,
        task: Value,
        part: &str,
        reports: u64,
    ) -> Value {
        json!({
            "worker": worker, "role": role, "area": area, "model": "claude-sonnet-5",
            "task": task, "part": part, "phase": "build", "turns": 2, "interrupted": 0,
            "cost_micro_usd": if reports > 0 { json!(1_000_000) } else { Value::Null },
            "cost_reports": reports, "token_reports": 2,
            "goal": null, "goal_version": null, "milestone": null,
            "rework_cause": null, "review_kind": null,
        })
    }

    /// The line of `lines` that starts with `name` after the margin.
    fn line_of<'a>(lines: &'a [String], name: &str) -> &'a str {
        lines
            .iter()
            .find(|line| line.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("no line for {name} in {lines:#?}"))
    }

    #[test]
    fn the_role_area_model_worker_and_task_splits_keep_unreported_cost_unknown() {
        let mut body = report(10_000_000);
        body["measurements"] = json!([
            measured(
                "web-lead",
                "area_lead",
                json!("web"),
                Value::Null,
                "build",
                2
            ),
            measured(
                "reviewer-1",
                "reviewer",
                Value::Null,
                json!("T-12"),
                "review",
                0
            ),
        ]);
        let roles = by_role(&body).unwrap();
        assert!(line_of(&roles, "Area leads").contains("$4.00"));
        assert!(
            line_of(&roles, "Review lead").contains("$0.00"),
            "a role without turns is a known zero"
        );
        let reviewers = line_of(&roles, "Reviewers");
        assert!(reviewers.contains("unavailable") && !reviewers.contains('$'));
        let areas = by_area(&body).unwrap();
        assert!(line_of(&areas, "web").contains("$9.00"));
        assert!(line_of(&areas, "Reviews (all areas)").contains("unavailable"));
        assert!(line_of(&by_model(&body).unwrap(), "claude-sonnet-5").contains("$10.00"));
        let workers = by_worker(&body).unwrap();
        assert!(line_of(&workers, "web-lead").ends_with("$4.00"));
        assert!(line_of(&workers, "reviewer-1").ends_with("unavailable"));
        let tasks = by_task(&body, None).unwrap();
        let task = line_of(&tasks, "T-12");
        assert!(
            task.contains("$3.00") && task.contains("unavailable"),
            "the build has no turn here; the review's turns reported nothing: {task}"
        );
        assert!(!line_of(&tasks, "T-3").contains("unavailable"));

        let view = json!({
            "task": "T-12", "build_micro_usd": 0, "review_micro_usd": 0,
            "total_micro_usd": 0, "turns": 2,
            "workers": [
                {"name": "reviewer-1", "role": "reviewer", "part": "review", "model": null, "proposals": ["P-3"], "turns": 2, "cost_micro_usd": 0},
            ],
            "measurements": [measured("reviewer-1", "reviewer", Value::Null, json!("T-12"), "review", 0)],
        });
        let lines = task_lines(&ok(view), true).unwrap();
        assert_eq!(
            lines[0],
            "T-12  unavailable  build $0.00 · review unavailable · 2 turns"
        );
        assert!(lines[1].ends_with("unavailable"), "{lines:#?}");
    }

    #[test]
    fn the_phase_split_names_coordination_apart_from_workers_with_several_subjects() {
        let mut body = attributed();
        body["measurements"][3]["role"] = json!("review_lead");
        let mut batch = body["measurements"][3].clone();
        batch["role"] = json!("reviewer");
        batch["cost_micro_usd"] = json!(500_000);
        body["measurements"].as_array_mut().unwrap().push(batch);
        let lines = by_phase(&body).unwrap();
        assert_eq!(
            lines[12..16],
            [
                "  Shared                            $3.50   35%",
                "    coordination (leads, main)      $3.00   30%",
                "    workers with several subjects   $0.50    5%",
                "  Unknown phase                     $0.00    0%",
            ]
        );
    }

    #[test]
    fn the_projects_list_sums_what_each_readable_project_cost() {
        let cost = |all: u64, today: u64, week: u64, tokens: u64| json!({"cost": {"all_time_micro_usd": all, "today_micro_usd": today, "week_micro_usd": week, "all_time_tokens": tokens, "all_time_reported": true, "today_reported": true, "week_reported": true}});
        let body = json!({"projects": [
            {"slug": "ledger", "name": "ledger", "overview": cost(12_340_000, 1_000_000, 5_000_000, 2_500_000)},
            {"slug": "web", "name": "web\u{1b}[2J", "overview": cost(660_000, 0, 660_000, 64_546)},
            {"slug": "old", "name": "old", "overview": null},
        ]});
        assert_eq!(
            projects_lines(&ok(body.clone())).unwrap(),
            [
                "PROJECT             ALL TIME         TODAY   LAST 7 DAYS        TOKENS",
                "  ledger              $12.34         $1.00         $5.00          2.5M",
                "  web\\u{1b}[2J         $0.66         $0.00         $0.66         64.5k",
                "  old            unavailable   unavailable   unavailable   unavailable",
                "",
                "TOTAL  $13.00 all time · $1.00 today · $5.66 last 7 days · 2.6M tokens",
                "1 project is not in the total: the daemon could not read it.",
                "The projects of this host that the daemon lets you read, without the projects a person removed. The amounts are the reported equivalents of supervised workers, not a bill.",
                DAYS_NOTE,
            ]
        );
        let none = projects_lines(&ok(json!({"projects": []}))).unwrap();
        assert_eq!(none[1], "  no project");
        assert_eq!(
            none[3],
            "TOTAL  $0.00 all time · $0.00 today · $0.00 last 7 days · 0 tokens"
        );
        let unread = projects_lines(&ok(
            json!({"projects": [{"slug": "old", "name": "old", "overview": null}]}),
        ))
        .unwrap();
        assert_eq!(
            unread[3],
            "TOTAL  unavailable all time · unavailable today · unavailable last 7 days · unavailable tokens",
            "no project read is unknown, not $0.00"
        );

        let mut unreported = body;
        unreported["projects"][1]["overview"]["cost"]["today_reported"] = json!(false);
        unreported["projects"][1]["overview"]["cost"]["all_time_reported"] = json!(false);
        unreported["projects"][1]["overview"]["cost"]["all_time_micro_usd"] = json!(0);
        let lines = projects_lines(&ok(unreported.clone())).unwrap();
        assert_eq!(
            lines[2], "  web\\u{1b}[2J   unavailable   unavailable         $0.66         64.5k",
            "a range whose turns reported no cost is unknown, not $0.00"
        );
        assert_eq!(
            lines[5..8],
            [
                "TOTAL  $12.34 all time · $1.00 today · $5.66 last 7 days · 2.6M tokens",
                "1 project is not in the total: the daemon could not read it.",
                "1 project has turns that reported no cost; its unavailable amounts are not in the total.",
            ]
        );
        unreported["projects"][0]["overview"]["cost"]["today_reported"] = json!(false);
        let lines = projects_lines(&ok(unreported)).unwrap();
        assert_eq!(
            lines[5],
            "TOTAL  $12.34 all time · unavailable today · $5.66 last 7 days · 2.6M tokens"
        );
        let refused = Response {
            status: 404,
            body: json!({"error": {"code": "not_found", "message": "no such route"}}),
        };
        assert!(matches!(
            projects_lines(&refused),
            Err(RemoteError::Refused { .. })
        ));
    }

    #[test]
    fn the_context_view_spreads_each_turns_requests_and_splits_the_cache_writes() {
        let spread =
            |median: u64, p90: u64, max: u64| json!({"median": median, "p90": p90, "max": max});
        let mut body = report(10_000_000);
        body["context"] = json!([
            {"role": "area_lead", "turns": 3, "context_reports": 2, "first": spread(30_000, 31_000, 31_000), "peak": spread(33_000, 60_000, 60_000), "cache_reports": 2, "cache_write_5m": 0, "cache_write_1h": 300},
            {"role": "task_worker", "turns": 6, "context_reports": 0, "first": null, "peak": null, "cache_reports": 0, "cache_write_5m": 0, "cache_write_1h": 0},
            {"role": "reviewer", "turns": 3, "context_reports": 3, "first": spread(40_000, 52_000, 52_000), "peak": spread(52_000, 90_000, 120_000), "cache_reports": 3, "cache_write_5m": 1_200, "cache_write_1h": 0},
        ]);
        let lines = context_lines(&ok(body.clone()), None, &utc).unwrap();
        assert_eq!(
            lines[..5],
            [
                "CONTEXT all time         REPORTED     FIRST    MEDIAN       P90      PEAK",
                "  Area leads         2 of 3 turns     30.0k     33.0k     60.0k     60.0k",
                "  Task workers       0 of 6 turns   unknown   unknown   unknown   unknown",
                "  Reviewers          3 of 3 turns     40.0k     52.0k     90.0k    120.0k",
                "A request's context is its input, cache read and cache write tokens. FIRST is the median of each turn's first request; MEDIAN, P90 and PEAK spread each turn's largest request, by the nearest rank. A turn of omp, or one recorded before fold measured context, reports no request.",
            ]
        );
        assert_eq!(
            lines[6..10],
            [
                "CACHE all time     TURNS   PROMPT   CACHE READ   CACHE WRITE   READ SHARE   WRITE 5M   WRITE 1H   SPLIT",
                "  Area leads           3     3.3k         3.0k           300          91%          0        300   2 of 3 turns",
                "  Task workers         6     6.6k         6.0k           600          91%    unknown    unknown   0 of 6 turns",
                "  Reviewers            3     3.3k         3.0k           300          91%       1.2k          0   3 of 3 turns",
            ],
            "a role without a turn is left out"
        );

        body["measurements"] = json!([unreported("build", None, 6)]);
        let unreported = context_lines(&ok(body), Some(at("2026-10-20T00:00:00Z")), &utc).unwrap();
        assert!(unreported[0].starts_with("CONTEXT since 20 Oct 2026, 00:00"));
        let workers = unreported
            .iter()
            .find(|line| line.starts_with("  Task workers") && line.contains("unavailable"))
            .unwrap_or_else(|| panic!("{unreported:#?}"));
        assert!(
            !workers.contains("6.6k"),
            "tokens no turn reported: {workers}"
        );

        let empty = context_lines(&ok(with(report(0), "context", json!([]))), None, &utc).unwrap();
        assert_eq!(empty[1], "  no turns");
    }
}
