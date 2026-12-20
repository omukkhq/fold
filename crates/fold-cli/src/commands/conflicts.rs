use std::io::Write;
use std::path::PathBuf;

use clap::Args;
use fold_cli::daemon_client::Response;
use hyper::Method;
use serde_json::Value;

use super::remote::{RemoteError, refusal, request_project};
use crate::output::{self, Item};

#[derive(Args, Debug)]
pub struct ConflictsArgs {
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

/// Prints the project's conflict report, starting the daemon when none runs.
pub fn run_conflicts(args: &ConflictsArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    let response = request_project(
        args.socket.as_deref(),
        args.project.as_deref(),
        Method::GET,
        "conflicts",
    )?;
    for line in conflict_lines(&response)? {
        output::line(out, &line)?;
    }
    Ok(())
}

fn number(value: &Value, key: &str) -> Result<u64, RemoteError> {
    value[key].as_u64().ok_or(RemoteError::Answer)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value[key].as_str().map(output::escape_control)
}

/// `3h 20m` for a wait in milliseconds: days and hours, hours and minutes, or minutes.
fn duration(millis: u64) -> String {
    let minutes = millis / 60_000;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ => format!("{}d {}h", minutes / 1440, minutes % 1440 / 60),
    }
}

fn side(value: &Value) -> Result<String, RemoteError> {
    let mut parts = vec![text(value, "task").ok_or(RemoteError::Answer)?];
    parts.extend(text(value, "proposal"));
    parts.extend(text(value, "workspace"));
    Ok(parts.join(" "))
}

/// The lines `fld conflicts` prints for one report, or the error the answer carries: the totals, then each conflicted file with how often it changed cleanly, then each pair of live tasks that touch the same paths.
fn conflict_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let body = &response.body;
    let mut items = Vec::new();
    let mut totals = Item::new(format!(
        "{} conflicted integrations in {} of {} proposals with recorded changes",
        number(body, "conflicts")?,
        number(body, "proposals")?,
        number(body, "touched")?,
    ));
    totals.detail(format!(
        "{} versions only moved a reviewed change onto a newer main",
        number(body, "conflict_only_versions")?
    ));
    totals.detail(match body["wait_ms"].as_u64() {
        Some(wait) => format!("median time from claim to integration: {}", duration(wait)),
        None => "no proposal integrated yet".to_owned(),
    });
    items.push(totals);
    let paths = body["paths"].as_array().ok_or(RemoteError::Answer)?;
    if !paths.is_empty() {
        let mut item = Item::new("Conflicted files, the most conflicted first");
        for path in paths {
            item.detail(format!(
                "{}: {} conflicts in {} proposals; {} of {} proposals that changed it had none",
                text(path, "path").ok_or(RemoteError::Answer)?,
                number(path, "conflicts")?,
                number(path, "proposals")?,
                number(path, "clean")?,
                number(path, "touched")?,
            ));
        }
        items.push(item);
    }
    let live = body["live"].as_array().ok_or(RemoteError::Answer)?;
    let mut item = Item::new(if live.is_empty() {
        "No live tasks touch the same paths"
    } else {
        "Live tasks that touch the same paths"
    });
    for pair in live {
        item.detail(format!(
            "{} and {}",
            side(&pair["first"])?,
            side(&pair["second"])?
        ));
        for shared in pair["paths"].as_array().ok_or(RemoteError::Answer)? {
            let first = shared[0].as_str().ok_or(RemoteError::Answer)?;
            let second = shared[1].as_str().ok_or(RemoteError::Answer)?;
            let line = if first == second {
                output::escape_control(first)
            } else {
                format!(
                    "{} and {}",
                    output::escape_control(first),
                    output::escape_control(second)
                )
            };
            item.deeper(line);
        }
        let more = number(pair, "more_paths")?;
        if more > 0 {
            item.deeper(format!("{more} more paths"));
        }
    }
    let more = number(body, "more_live")?;
    if more > 0 {
        item.detail(format!("{more} more pairs"));
    }
    items.push(item);
    Ok(output::items(items))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn answer(body: Value) -> Response {
        Response { status: 200, body }
    }

    #[test]
    fn the_report_lists_totals_files_and_live_pairs() {
        let lines = conflict_lines(&answer(json!({
            "conflicts": 3,
            "proposals": 2,
            "touched": 9,
            "conflict_only_versions": 1,
            "wait_ms": 12_000_000,
            "paths": [{"path": "web/a.ts", "conflicts": 2, "proposals": 1, "touched": 4, "clean": 3}],
            "live": [{
                "first": {"task": "T-1", "proposal": "P-2", "workspace": null},
                "second": {"task": "T-3", "proposal": null, "workspace": "ws-4"},
                "paths": [["web/a.ts", "web"], ["web/b.ts", "web/b.ts"]],
                "more_paths": 1,
            }],
            "more_live": 0,
        })))
        .unwrap();
        assert_eq!(
            lines,
            [
                "3 conflicted integrations in 2 of 9 proposals with recorded changes",
                "  ↳ 1 versions only moved a reviewed change onto a newer main",
                "  ↳ median time from claim to integration: 3h 20m",
                "",
                "Conflicted files, the most conflicted first",
                "  ↳ web/a.ts: 2 conflicts in 1 proposals; 3 of 4 proposals that changed it had none",
                "",
                "Live tasks that touch the same paths",
                "  ↳ T-1 P-2 and T-3 ws-4",
                "    ↳ web/a.ts and web",
                "    ↳ web/b.ts",
                "    ↳ 1 more paths",
            ]
        );
    }

    #[test]
    fn an_empty_report_says_so() {
        let lines = conflict_lines(&answer(json!({
            "conflicts": 0,
            "proposals": 0,
            "touched": 0,
            "conflict_only_versions": 0,
            "wait_ms": null,
            "paths": [],
            "live": [],
            "more_live": 0,
        })))
        .unwrap();
        assert_eq!(lines[2], "  ↳ no proposal integrated yet");
        assert_eq!(lines.last().unwrap(), "No live tasks touch the same paths");
    }

    #[test]
    fn a_wait_reads_in_minutes_hours_or_days() {
        assert_eq!(duration(59_000), "0m");
        assert_eq!(duration(3_600_000), "1h 0m");
        assert_eq!(duration(90_000_000), "1d 1h");
    }
}
