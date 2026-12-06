#![cfg(test)]

use fold_store::testing::eventually;
use serde_json::json;

use crate::common::acceptance::{Harness, WAIT};

/// The messages from fold to `agent` that a task watch sent, oldest first.
async fn watch_messages(h: &Harness, agent: &str) -> Vec<String> {
    h.fold_messages(agent)
        .await
        .into_iter()
        .filter(|body| body.contains("watch"))
        .collect()
}

/// Waits until `agent` holds `count` watch messages and returns them.
async fn until_watch_messages(h: &Harness, agent: &str, count: usize) -> Vec<String> {
    eventually(WAIT, async || {
        let messages = watch_messages(h, agent).await;
        if messages.len() == count {
            Ok(messages)
        } else {
            Err(messages)
        }
    })
    .await
}

/// `backend` builds `task` and the reviewer integrates it, so the task is Done.
async fn integrate(h: &Harness, task: &str, file: &str) {
    let work = h.start_work("backend", task).await;
    work.write(&[(file, "done\n")]);
    let proposal = h.propose("backend", &work, "Build the task").await;
    h.give_review("review", &proposal).await;
    h.approve(&proposal).await;
    h.call("review", "integrate_proposal", json!({"id": proposal}))
        .await;
}

/// Acceptance 60: an agent watches two tasks without blocking its turn. The frontend agent calls `watch_tasks` with two backend tasks and goes on with its work. When the first task is integrated, fold sends it one message that names the task; when the second is, one more message and a last one that says every watched task is Done, and the watch ends.
#[tokio::test]
async fn acceptance_60_a_watch_tells_each_done_task_and_the_end() {
    let h = Harness::start().await;
    let login = h
        .create_task_for("frontend", "backend", "Add the login endpoint")
        .await;
    let logout = h
        .create_task_for("frontend", "backend", "Add the logout endpoint")
        .await;
    let watched = h
        .call(
            "frontend",
            "watch_tasks",
            json!({"tasks": [login, logout, login]}),
        )
        .await;
    assert_eq!(watched["watching"], json!([login, logout]), "{watched}");
    assert_eq!(watched["done"], json!([]), "{watched}");
    assert!(watch_messages(&h, "frontend").await.is_empty());

    integrate(&h, &login, "src/login.txt").await;
    let first = until_watch_messages(&h, "frontend", 1).await;
    assert!(
        first[0].starts_with(&format!("{login} is Done: Add the login endpoint.")),
        "{first:?}"
    );

    integrate(&h, &logout, "src/logout.txt").await;
    let all = until_watch_messages(&h, "frontend", 3).await;
    assert!(
        all[1].starts_with(&format!("{logout} is Done: Add the logout endpoint.")),
        "{all:?}"
    );
    assert_eq!(
        all[2],
        format!("Every task you watched is Done: {login}, {logout}. The watch has ended.")
    );
    let ended = h.call("frontend", "unwatch_tasks", json!({})).await;
    assert_eq!(ended["watching"], json!([]), "{ended}");
    assert!(watch_messages(&h, "backend").await.is_empty());
}

/// Acceptance 60, at once: a task that is Done already is reported in the call itself, with the last message, so the watch ends at once.
#[tokio::test]
async fn acceptance_60_a_done_task_is_reported_at_once() {
    let h = Harness::start().await;
    let login = h
        .create_task_for("frontend", "backend", "Add the login endpoint")
        .await;
    integrate(&h, &login, "src/login.txt").await;
    let watched = h
        .call("frontend", "watch_tasks", json!({"tasks": [login]}))
        .await;
    assert_eq!(watched["watching"], json!([]), "{watched}");
    assert_eq!(watched["done"], json!([login]), "{watched}");
    let messages = watch_messages(&h, "frontend").await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(
        messages[1],
        format!("Every task you watched is Done: {login}. The watch has ended.")
    );
}

/// Acceptance 60, unwatch and refusals: `unwatch_tasks` ends a watch without a message, and an empty list or an unknown task watches nothing.
#[tokio::test]
async fn acceptance_60_unwatch_ends_the_watch_and_bad_input_is_refused() {
    let h = Harness::start().await;
    let login = h
        .create_task_for("frontend", "backend", "Add the login endpoint")
        .await;
    let logout = h
        .create_task_for("frontend", "backend", "Add the logout endpoint")
        .await;
    let empty = h
        .refused("frontend", "watch_tasks", json!({"tasks": []}))
        .await;
    assert_eq!(empty["code"], "invalid_request", "{empty}");
    let unknown = h
        .refused("frontend", "watch_tasks", json!({"tasks": [login, "T-99"]}))
        .await;
    assert_eq!(unknown["code"], "task_not_found", "{unknown}");
    let none = h.call("frontend", "unwatch_tasks", json!({})).await;
    assert_eq!(none["watching"], json!([]), "{none}");

    h.call("frontend", "watch_tasks", json!({"tasks": [login, logout]}))
        .await;
    let left = h
        .call("frontend", "unwatch_tasks", json!({"tasks": [login]}))
        .await;
    assert_eq!(left["watching"], json!([logout]), "{left}");
    integrate(&h, &login, "src/login.txt").await;
    let gone = h.call("frontend", "unwatch_tasks", json!({})).await;
    assert_eq!(gone["watching"], json!([]), "{gone}");
    integrate(&h, &logout, "src/logout.txt").await;
    assert!(watch_messages(&h, "frontend").await.is_empty());
}

/// Acceptance 60, archived tasks: an archived task never becomes Done, so a watch refuses it with `task_closed`, and a watched task that is archived later leaves the watch without a message, so the watch can still end.
#[tokio::test]
async fn acceptance_60_an_archived_task_leaves_the_watch() {
    let h = Harness::start().await;
    let login = h
        .create_task_for("frontend", "backend", "Add the login endpoint")
        .await;
    let logout = h
        .create_task_for("frontend", "backend", "Add the logout endpoint")
        .await;
    let old = h
        .create_task_for("frontend", "backend", "Add the old endpoint")
        .await;
    h.call("frontend", "archive_task", json!({"id": old})).await;
    let closed = h
        .refused("frontend", "watch_tasks", json!({"tasks": [login, old]}))
        .await;
    assert_eq!(closed["code"], "task_closed", "{closed}");

    let watched = h
        .call("frontend", "watch_tasks", json!({"tasks": [login, logout]}))
        .await;
    assert_eq!(watched["watching"], json!([login, logout]), "{watched}");
    h.call("frontend", "archive_task", json!({"id": logout}))
        .await;
    eventually(WAIT, async || {
        let left = h
            .call("frontend", "unwatch_tasks", json!({"tasks": []}))
            .await;
        if left["watching"] == json!([login]) {
            Ok(())
        } else {
            Err(left)
        }
    })
    .await;
    integrate(&h, &login, "src/login.txt").await;
    let all = until_watch_messages(&h, "frontend", 2).await;
    assert_eq!(
        all[1],
        format!("Every task you watched is Done: {login}. The watch has ended.")
    );
}

/// Each watch message from fold to `agent`, oldest first, with whether it is marked `no_reply`.
async fn watch_rows(h: &Harness, agent: &str) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT m.body, m.no_reply FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         JOIN agents a ON a.id = w.agent_id
         WHERE a.name = ?1 AND m.sender_kind = 'fold' AND m.body LIKE '%watch%'
         ORDER BY m.number",
    )
    .bind(agent)
    .fetch_all(h.handle.store.read())
    .await
    .unwrap()
}

/// Waits until `agent` holds `count` watch messages and returns them with their `no_reply` marks.
async fn until_watch_rows(h: &Harness, agent: &str, count: usize) -> Vec<(String, bool)> {
    eventually(WAIT, async || {
        let rows = watch_rows(h, agent).await;
        if rows.len() == count {
            Ok(rows)
        } else {
            Err(rows)
        }
    })
    .await
}

const MAIN: &str = "frontend";

/// The main agent `MAIN` creates five human tasks, `watcher` watches them with `notify`, and the main agent marks each Done. Returns the tasks.
async fn watch_five_done(h: &Harness, watcher: &str, notify: Option<&str>) -> Vec<String> {
    h.make_main(MAIN).await;
    let mut tasks = Vec::new();
    for number in 1..=5 {
        let created = h
            .call(
                MAIN,
                "create_task",
                json!({"title": format!("Check page {number}"), "kind": "human"}),
            )
            .await;
        tasks.push(created["id"].as_str().unwrap().to_owned());
    }
    let mut arguments = json!({"tasks": tasks});
    if let Some(notify) = notify {
        arguments["notify"] = json!(notify);
    }
    let watched = h.call(watcher, "watch_tasks", arguments).await;
    assert_eq!(watched["watching"], json!(tasks), "{watched}");
    for task in &tasks {
        h.call(MAIN, "complete_task", json!({"id": task})).await;
    }
    tasks
}

fn every_done(tasks: &[String]) -> String {
    format!(
        "Every task you watched is Done: {}. The watch has ended.",
        tasks.join(", ")
    )
}

/// Acceptance 60, many tasks for the main agent: a watch of more than three tasks without `notify` tells the main agent each Done task only in its digest, as a message marked `no_reply`, so the last message is the only one that needs a turn.
#[tokio::test]
async fn acceptance_60_many_watched_tasks_reach_the_main_agent_in_its_digest() {
    let h = Harness::start_without_leads().await;
    let tasks = watch_five_done(&h, MAIN, None).await;
    let rows = until_watch_rows(&h, MAIN, 6).await;
    let (last, others) = rows.split_last().unwrap();
    assert_eq!(*last, (every_done(&tasks), false));
    for ((body, no_reply), task) in others.iter().zip(&tasks) {
        assert!(body.starts_with(&format!("{task} is Done: ")), "{body}");
        assert!(*no_reply, "{body}");
    }
}

/// Acceptance 60, many tasks for an agent without a digest: a watch of more than three tasks without `notify` sends another agent only the last message.
#[tokio::test]
async fn acceptance_60_many_watched_tasks_give_another_agent_only_the_last_message() {
    let h = Harness::start_without_leads().await;
    let tasks = watch_five_done(&h, "backend", None).await;
    let rows = until_watch_rows(&h, "backend", 1).await;
    assert_eq!(rows, vec![(every_done(&tasks), false)]);
    assert!(watch_rows(&h, MAIN).await.is_empty());
}

/// Acceptance 60, `notify` each: a watch of many tasks with `notify` each sends one message for each Done task and the last message, none of them marked `no_reply`.
#[tokio::test]
async fn acceptance_60_notify_each_tells_each_of_many_watched_tasks() {
    let h = Harness::start_without_leads().await;
    let tasks = watch_five_done(&h, MAIN, Some("each")).await;
    let rows = until_watch_rows(&h, MAIN, 6).await;
    let (last, others) = rows.split_last().unwrap();
    assert_eq!(*last, (every_done(&tasks), false));
    for ((body, no_reply), task) in others.iter().zip(&tasks) {
        assert!(body.starts_with(&format!("{task} is Done: ")), "{body}");
        assert!(!*no_reply, "{body}");
    }
}

/// Acceptance 60, `notify` last for few tasks: a watch of two tasks with `notify` last sends another agent only the last message, and an unknown `notify` is refused.
#[tokio::test]
async fn acceptance_60_notify_last_applies_to_few_tasks_too() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut tasks = Vec::new();
    for title in ["Check the login page", "Check the logout page"] {
        let created = h
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "kind": "human"}),
            )
            .await;
        tasks.push(created["id"].as_str().unwrap().to_owned());
    }
    let refused = h
        .refused(
            "backend",
            "watch_tasks",
            json!({"tasks": tasks, "notify": "some"}),
        )
        .await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    h.call(
        "backend",
        "watch_tasks",
        json!({"tasks": tasks, "notify": "last"}),
    )
    .await;
    for task in &tasks {
        h.call(MAIN, "complete_task", json!({"id": task})).await;
    }
    let rows = until_watch_rows(&h, "backend", 1).await;
    assert_eq!(rows, vec![(every_done(&tasks), false)]);
}

/// Acceptance 60, the digest: the per-task notices of a watch with `notify` last start no turn of the main agent. They wait in its digest, and the last message, which needs a turn, takes the digest with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_60_per_task_notices_wait_in_the_main_agents_digest() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut inbox = h.register_inbox(MAIN).await;
    let mut tasks = Vec::new();
    for number in 1..=4 {
        let created = h
            .call(
                MAIN,
                "create_task",
                json!({"title": format!("Check page {number}"), "kind": "human"}),
            )
            .await;
        tasks.push(created["id"].as_str().unwrap().to_owned());
    }
    h.call(MAIN, "watch_tasks", json!({"tasks": tasks})).await;
    let (last_task, first) = tasks.split_last().unwrap();
    for task in first {
        h.call(MAIN, "complete_task", json!({"id": task})).await;
    }
    let main = fold_core::AgentName::parse(MAIN).unwrap();
    eventually(WAIT, async || {
        match h.handle.push.waiting_in_digest(&main) {
            3 => Ok(()),
            waiting => Err(waiting),
        }
    })
    .await;
    assert_eq!(inbox.try_next(), None, "a per-task notice posts nothing");

    h.call(MAIN, "complete_task", json!({"id": last_task}))
        .await;
    let end = every_done(&tasks);
    let post = tokio::time::timeout(WAIT, async {
        loop {
            let post = inbox.next().await;
            if post.contains(&end) {
                return post;
            }
        }
    })
    .await
    .expect("the last message is pushed at once");
    assert!(post.contains("fold digest, no action needed (4)"), "{post}");
    assert_eq!(h.handle.push.waiting_in_digest(&main), 0);
}

/// Acceptance 60, the mode of each task: a watch of three tasks without `notify` tells each of them, and a later call of four other tasks without `notify` watches only those four with last, so another agent gets the three per-task messages and the last message.
#[tokio::test]
async fn acceptance_60_each_task_keeps_the_notify_of_its_own_call() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut tasks = Vec::new();
    for number in 1..=7 {
        let created = h
            .call(
                MAIN,
                "create_task",
                json!({"title": format!("Check page {number}"), "kind": "human"}),
            )
            .await;
        tasks.push(created["id"].as_str().unwrap().to_owned());
    }
    let (few, many) = tasks.split_at(3);
    h.call("backend", "watch_tasks", json!({"tasks": few}))
        .await;
    h.call("backend", "watch_tasks", json!({"tasks": many}))
        .await;
    for task in &tasks {
        h.call(MAIN, "complete_task", json!({"id": task})).await;
    }
    let rows = until_watch_rows(&h, "backend", 4).await;
    let (last, others) = rows.split_last().unwrap();
    assert_eq!(*last, (every_done(&tasks), false));
    for ((body, no_reply), task) in others.iter().zip(few) {
        assert!(body.starts_with(&format!("{task} is Done: ")), "{body}");
        assert!(!*no_reply, "{body}");
    }
}
