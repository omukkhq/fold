use std::path::Path;
use std::time::Instant;

use serde_json::json;

use super::fixture::{Sizes, append_line, path_of, prepend_line};
use super::routes::Client;
use super::session::Session;
use super::{BenchResult, fail};

/// Who acts in the integration target: the main agent builds both proposals, and a signed-in human integrates them, which approves each in the same action, since no agent approves or integrates its own work.
pub struct Agents<'a> {
    pub main: &'a Session,
    pub human: &'a mut Client,
    pub slug: &'a str,
}

/// Times a human's integration (`POST /proposals/{id}/integrate`, the same integration procedure as the `integrate_proposal` tool) of a proposal whose base is one revision behind main.
///
/// Per sample, two task workspaces start from the same head and change the same files at different ends (a line at the top, a line at the bottom). The first proposal integrates on the fast path and is not timed; the second needs the merge.
pub async fn measure(
    agents: &mut Agents<'_>,
    root: &Path,
    sizes: Sizes,
    samples: usize,
) -> BenchResult<Vec<f64>> {
    let mut timings = Vec::new();
    for sample in 0..samples {
        let first_task = agents
            .main
            .create_task(&format!("bench integration {sample} a"))
            .await?;
        let second_task = agents
            .main
            .create_task(&format!("bench integration {sample} b"))
            .await?;
        let (_, first_path) = agents.main.create_workspace(&first_task).await?;
        let (_, second_path) = agents.main.create_workspace(&second_task).await?;
        let first_directory = root.join(first_path);
        let second_directory = root.join(second_path);
        for index in 0..sizes.proposal_files {
            let file = path_of(index, sizes.directories);
            prepend_line(&first_directory.join(&file), "first proposal")?;
            append_line(&second_directory.join(&file), "second proposal")?;
        }
        let files: Vec<String> = (0..sizes.proposal_files)
            .map(|index| path_of(index, sizes.directories))
            .collect();
        let first = propose(agents.main, &first_task, "first", &files).await?;
        let second = propose(agents.main, &second_task, "second", &files).await?;
        integrate(agents, &first).await?;
        let start = Instant::now();
        integrate(agents, &second).await?;
        timings.push(start.elapsed().as_secs_f64());
        for directory in [first_directory, second_directory] {
            std::fs::remove_dir_all(directory)?;
        }
    }
    Ok(timings)
}

/// Creates the proposal of `task`, whose changed files are `files`, and returns its public id, such as `P-3`.
async fn propose(
    session: &Session,
    task: &str,
    title: &str,
    files: &[String],
) -> BenchResult<String> {
    let intent = json!({
        "summary": "Adds a line to each file.",
        "parts": [{"name": "Lines", "does": "Adds one line to each file.", "files": files}],
    });
    let created = session
        .call(
            "create_proposal",
            json!({"intent": intent, "task": task, "title": title }),
        )
        .await?;
    match created["id"].as_str() {
        Some(id) => Ok(id.to_owned()),
        None => fail("create_proposal returned no id"),
    }
}

async fn integrate(agents: &mut Agents<'_>, proposal: &str) -> BenchResult<()> {
    let outcome = agents
        .human
        .post(
            agents.slug,
            &format!("/proposals/{proposal}/integrate"),
            &json!({ "expected_version": 1 }),
        )
        .await?;
    if outcome["result"] != "succeeded" {
        return fail(format!("{proposal} did not integrate: {outcome}"));
    }
    Ok(())
}
