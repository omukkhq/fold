#![cfg(test)]

// The supervised omp review lead runs on the real `fld omp-agent` adapter and the scripted omp of `mixed_review`. It gives a Claude Code task worker's proposal (`fld dev stub`) to a reviewer that it starts: an omp reviewer, which fixes the proposal in its own review checkout, runs the narrow test of its fix there with its shell, sends the fix with `submit_review_fix` and approves the fixed version in fold's next turn, whether the fix becomes that version at once or after fold's proposal checks pass; or a Claude Code reviewer (`fld dev stub`), which approves it. The omp reviewer's file tools refuse a batch checkout and the project folder with the reasons Claude Code's hook gives, and its shell runs only in its checkout or its start folder. `mixed_review::the_omp_review_lead_hands_off_into_a_new_session_with_its_note` and `mixed_review::the_omp_review_leads_context_overflows_into_a_new_session` hold the review lead's hand-off.

use std::fs;

use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::mixed_review::{
    Building, CHECKS, CLAUDE_REVIEWER, INTEGRATION_CHECKS, OMP_REVIEWER, get, reviewed, worker,
};

/// The lead's turns, the workers' and the integration run fold's commands on a loaded test host, so they get longer than one fold step.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// Waits until the run's task is Done, and gives it.
async fn done(run: &Building) -> Value {
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        if task["status"] == "done" {
            Ok(task)
        } else {
            Err(task)
        }
    })
    .await
}

/// The reviewer `inspector` that the omp review lead started, on `runtime`.
async fn started_by_the_review_lead(run: &Building, runtime: &str) {
    let view = get(&run.api, "/workers").await;
    let inspector = worker(&view, "inspector");
    assert_eq!(inspector["route"]["runtime"], runtime, "{inspector}");
    assert_eq!(inspector["started_by"], "review-lead", "{inspector}");
    assert_eq!(worker(&view, "review-lead")["route"]["runtime"], "omp");
}

#[tokio::test]
async fn acceptance_119_an_omp_reviewer_fixes_the_proposal_in_its_own_checkout_and_approves_the_fix()
 {
    let run = fixed_and_integrated(INTEGRATION_CHECKS).await;
    let log = run.log();
    assert_eq!(log["fixed"], "v2", "{log}");
    assert!(
        log["checkout_read"]
            .as_str()
            .unwrap()
            .contains("Hello, world!"),
        "{log}"
    );
    // A send after the fix waits for fold's turn of the fixed version.
    assert_eq!(
        log["after_fix"],
        "stop after sending a fix: fold gives you the fixed version in a new turn"
    );
    // The file tools refuse what Claude Code's hook refuses, with its reasons.
    assert_eq!(
        log["batch_edit"],
        "a batch checkout mixes every member and never becomes a version; call create_review_checkout for the member you fix and edit there"
    );
    assert_eq!(
        log["main_edit"],
        "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/"
    );
    assert_eq!(log["checkout_shell"], "exit status 0\nHello, fold!\n");
    let start = run.root.join(".fold/workers/inspector/start");
    assert_eq!(
        log["start_shell"],
        format!("exit status 0\n{}\n", start.display())
    );
    assert!(
        log["main_shell"].as_str().unwrap().starts_with(
            "fold runs your shell commands only in your own workspaces or in your start folder "
        ),
        "{log}"
    );
    assert_eq!(
        log["shell_after_fix"],
        "stop after sending a fix: fold gives you the fixed version in a new turn"
    );
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

/// A fix that fold's proposal checks gate becomes the next version once they pass, and fold's message about it brings that version to the omp reviewer as its next turn.
#[tokio::test]
async fn acceptance_119_an_omp_reviewers_fix_waits_for_its_checks_and_then_comes_back_to_it() {
    let run = fixed_and_integrated(CHECKS).await;
    let log = run.log();
    assert_eq!(log["fixed"], "running", "{log}");
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

/// The run where the omp review lead gave the greeting proposal to an omp reviewer, in a project with `checks`, once the reviewer's fix integrated: the task is Done and the project folder holds the fix.
async fn fixed_and_integrated(checks: &str) -> Building {
    let (run, proposal) = reviewed(OMP_REVIEWER, "Hello, world!", &json!([]), checks).await;
    let task = done(&run).await;
    assert_eq!(task["proposal"]["id"], proposal.as_str());
    started_by_the_review_lead(&run, "omp").await;
    eventually(WAIT, async || {
        let main = fs::read_to_string(run.root.join("greeting.txt")).unwrap_or_default();
        if main == "Hello, fold!\n" {
            Ok(())
        } else {
            Err(main)
        }
    })
    .await;
    let detail = get(&run.api, &format!("/proposals/{proposal}")).await;
    assert_eq!(detail["summary"]["author"], "builder", "{detail}");
    run
}

#[tokio::test]
async fn acceptance_119_an_omp_review_lead_gives_a_proposal_to_a_claude_code_reviewer() {
    let approve = json!([{"steps": [{"call": {"tool": "submit_review", "arguments": {
        "id": "P-1", "version": 1, "verdict": "approve", "body": "The greeting names fold."
    }}}]}]);
    let (run, proposal) = reviewed(
        CLAUDE_REVIEWER,
        "Hello, fold!",
        &approve,
        INTEGRATION_CHECKS,
    )
    .await;
    assert_eq!(proposal, "P-1");
    let task = done(&run).await;
    assert_eq!(task["proposal"]["id"], "P-1");
    started_by_the_review_lead(&run, "claude").await;
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}
