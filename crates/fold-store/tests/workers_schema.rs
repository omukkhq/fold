use fold_core::accounts::AccountName;
use fold_core::roles::AreaProfile;
use fold_core::status::TaskStatus;
use fold_core::{AgentName, DependencyOrigin, ProposalId, Role, TaskId, Timestamp, WorkerState};
use fold_store::Store;
use fold_store::agents::{self, NewWorkerProcess, TurnTotals};

use crate::common::{count, exec, open};

const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'web-worker', 0), (3, 'api-lead', 0), (4, 'review-lead', 0), (5, 'author', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (5, 5, 'author', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0), (12, 'server', 'sage', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0);
INSERT INTO task_labels (task_id, label_id) VALUES (1, 11);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 3, 2, 5, 'p', 0, 0);
";

/// Writes `task`'s status cache the way recompute does: `fold_core::status::calculate` of the facts that `load_facts` reads. Returns the status.
#[cfg(test)]
async fn recalculate(store: &Store, task: TaskId) -> TaskStatus {
    store
        .write(async |tx| {
            let loaded = fold_store::tasks::load_facts(tx.conn(), &[task])
                .await?
                .pop()
                .unwrap();
            let calculated = fold_core::status::calculate(&loaded.facts);
            fold_store::tasks::write_cache(tx, task, calculated.status, calculated.blocked())
                .await?;
            Ok::<_, fold_store::StoreError>(calculated.status)
        })
        .await
        .unwrap()
}

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for statement in ROWS.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    (dir, store)
}

/// The areas but the built-in area main, which every project has.
#[cfg(test)]
async fn led_areas(store: &Store) -> Vec<agents::AreaRow> {
    let mut areas = agents::list_areas(store.read()).await.unwrap();
    areas.retain(|area| !area.name.is_main());
    areas
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
async fn process(
    store: &Store,
    agent_id: i64,
    role: Role,
    area_id: Option<i64>,
    session: &str,
) -> i64 {
    store
        .write(async |tx| {
            agents::insert_worker_process(
                tx,
                &NewWorkerProcess {
                    agent_id,
                    role,
                    area_id,
                    model: None,
                    session_id: session,
                    started_by: "human:ana",
                    now: at(10),
                },
            )
            .await
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn an_area_has_one_lead_for_good_and_one_label() {
    let (_dir, store) = seeded().await;
    let web = fold_core::AreaName::parse("web").unwrap();
    let ui = fold_core::LabelName::parse("ui").unwrap();
    let label = agents::label_id(store.read(), &ui).await.unwrap().unwrap();
    let area = store
        .write(async |tx| agents::insert_area(tx, &web, label, "main", at(1)).await)
        .await
        .unwrap();
    let same_label = exec(
        &store,
        "INSERT INTO areas (name, label_id, created_by, created_at) VALUES ('site', 11, 'main', 0)",
    )
    .await
    .unwrap_err();
    assert_eq!(same_label.constraint().as_deref(), Some("areas.label_id"));
    store
        .write(async |tx| agents::set_area_lead(tx, area, 1).await)
        .await
        .unwrap();
    let second = store
        .write(async |tx| agents::set_area_lead(tx, area, 3).await)
        .await
        .unwrap_err();
    assert!(second.to_string().contains("areas_lead_once"), "{second}");
    let row = agents::find_area(store.read(), &web)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.lead, Some(AgentName::parse("web-lead").unwrap()));
    assert_eq!(row.label, ui);
    assert_eq!(led_areas(&store).await, vec![row]);
    exec(
        &store,
        "INSERT INTO areas (name, label_id, created_by, created_at) VALUES ('api', 12, 'main', 0)",
    )
    .await
    .unwrap();
    let lead_twice = exec(
        &store,
        "UPDATE areas SET lead_agent_id = 1 WHERE name = 'api'",
    )
    .await
    .unwrap_err();
    assert_eq!(
        lead_twice.constraint().as_deref(),
        Some("areas.lead_agent_id")
    );
    assert!(exec(&store, "DELETE FROM areas").await.is_err());
}

#[tokio::test]
async fn every_project_has_the_area_main_without_a_lead_and_keeps_its_label() {
    let (_dir, store) = seeded().await;
    let main = agents::find_area(store.read(), &fold_core::AreaName::main())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(main.label, fold_core::LabelName::main());
    assert_eq!(main.lead, None);
    assert_eq!(main.profile, AreaProfile::default());
    for sql in [
        "UPDATE areas SET lead_agent_id = 1 WHERE name = 'main'",
        "UPDATE areas SET instructions = 'draw' WHERE name = 'main'",
        "UPDATE areas SET model = 'opus' WHERE name = 'main'",
        "INSERT INTO area_mcp_servers (area_id, position, name) VALUES ((SELECT id FROM areas WHERE name = 'main'), 0, 'fold')",
        "INSERT INTO area_deny_commands (area_id, position, rule) VALUES ((SELECT id FROM areas WHERE name = 'main'), 0, 'Bash(psql:*)')",
    ] {
        let refused = exec(&store, sql).await.unwrap_err();
        assert!(
            refused.to_string().contains("areas_main_without_lead"),
            "{sql}: {refused}"
        );
    }
    for sql in [
        "UPDATE labels SET name = 'core' WHERE name = 'main'",
        "DELETE FROM labels WHERE name = 'main'",
    ] {
        let refused = exec(&store, sql).await.unwrap_err();
        assert!(
            refused.to_string().contains("labels_main_kept"),
            "{sql}: {refused}"
        );
    }
    exec(
        &store,
        "UPDATE labels SET color = 'gold' WHERE name = 'main'",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn an_area_profile_changes_while_its_lead_stays_set_once() {
    let (_dir, store) = seeded().await;
    let web = fold_core::AreaName::parse("web").unwrap();
    let area = store
        .write(async |tx| agents::insert_area(tx, &web, 11, "main", at(1)).await)
        .await
        .unwrap();
    let fresh = agents::find_area(store.read(), &web)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.profile, AreaProfile::default());
    store
        .write(async |tx| agents::set_area_lead(tx, area, 1).await)
        .await
        .unwrap();
    let design = AreaProfile {
        instructions: Some("draw screens in Pencil".to_owned()),
        model: Some("opus".to_owned()),
        advisor: None,
        mcp: Some(vec!["pencil".to_owned(), "fold".to_owned()]),
        deny_commands: Some(vec![
            "Bash(psql:*)".to_owned(),
            "Bash(docker exec:*)".to_owned(),
        ]),
    };
    store
        .write(async |tx| agents::set_area_profile(tx, area, &design).await)
        .await
        .unwrap();
    let row = agents::find_area(store.read(), &web)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.profile, design);
    assert_eq!(row.lead, Some(AgentName::parse("web-lead").unwrap()));
    assert_eq!(led_areas(&store).await, vec![row]);

    let fewer = AreaProfile {
        mcp: Some(vec!["fold".to_owned()]),
        ..AreaProfile::default()
    };
    store
        .write(async |tx| agents::set_area_profile(tx, area, &fewer).await)
        .await
        .unwrap();
    let row = agents::find_area(store.read(), &web)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.profile, fewer);
    assert_eq!(
        count(&store, "SELECT count(*) FROM area_mcp_servers").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT count(*) FROM area_deny_commands").await,
        0,
        "a profile without denied commands clears them"
    );
    let denies = AreaProfile {
        deny_commands: Some(vec!["Bash(ssh:*)".to_owned(), "Bash(psql:*)".to_owned()]),
        ..fewer.clone()
    };
    store
        .write(async |tx| agents::set_area_profile(tx, area, &denies).await)
        .await
        .unwrap();
    let listed = led_areas(&store).await;
    assert_eq!(listed[0].profile, denies, "the rules keep their order");

    let cleared = exec(
        &store,
        "UPDATE areas SET lead_agent_id = NULL WHERE name = 'web'",
    )
    .await
    .unwrap_err();
    assert!(cleared.to_string().contains("areas_lead_once"), "{cleared}");
    let renamed = exec(&store, "UPDATE areas SET name = 'site' WHERE name = 'web'")
        .await
        .unwrap_err();
    assert!(renamed.to_string().contains("areas_lead_once"), "{renamed}");
    let twice = exec(
        &store,
        "INSERT INTO area_mcp_servers (area_id, position, name) VALUES ((SELECT id FROM areas WHERE name = 'web'), 5, 'fold')",
    )
    .await
    .unwrap_err();
    assert_eq!(
        twice.constraint().as_deref(),
        Some("area_mcp_servers.area_id, area_mcp_servers.name")
    );
    let rule_twice = exec(
        &store,
        "INSERT INTO area_deny_commands (area_id, position, rule) VALUES ((SELECT id FROM areas WHERE name = 'web'), 5, 'Bash(psql:*)')",
    )
    .await
    .unwrap_err();
    assert_eq!(
        rule_twice.constraint().as_deref(),
        Some("area_deny_commands.area_id, area_deny_commands.rule")
    );
    let blank = exec(
        &store,
        "UPDATE areas SET instructions = '  ' WHERE name = 'web'",
    )
    .await
    .unwrap_err();
    assert_eq!(
        blank.constraint().as_deref(),
        Some("areas_instructions_present")
    );
}

#[tokio::test]
async fn a_worker_process_keeps_its_role_area_and_session_and_binds_its_own_kind_of_work() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0)",
    )
    .await
    .unwrap();
    let no_area = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at) VALUES (1, 'area_lead', 's0', 'starting', 'main', 0)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        no_area.constraint().as_deref(),
        Some("worker_processes_area_of_role")
    );
    let lead = process(&store, 1, Role::AreaLead, Some(11), "s1").await;
    let task_worker = process(&store, 2, Role::TaskWorker, Some(11), "s2").await;
    let reviewer = process(&store, 4, Role::Reviewer, None, "s4").await;
    let twice = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, area_id, session_id, state, started_by, started_at) VALUES (1, 'area_lead', 11, 's9', 'starting', 'main', 0)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        twice.constraint().as_deref(),
        Some("worker_processes.agent_id")
    );
    let task = TaskId::from_number(1).unwrap();
    let proposal = ProposalId::from_number(3).unwrap();
    store
        .write(async |tx| {
            assert!(agents::bind_task(tx, task_worker, task).await?);
            assert!(
                agents::bind_task(tx, task_worker, task).await?,
                "a task named twice counts as bound"
            );
            assert!(!agents::bind_task(tx, task_worker, TaskId::from_number(9).unwrap()).await?);
            assert!(agents::bind_proposal(tx, reviewer, proposal).await?);
            assert!(
                agents::bind_proposal(tx, reviewer, proposal).await?,
                "a proposal named twice counts as bound"
            );
            assert!(
                !agents::bind_proposal(tx, reviewer, ProposalId::from_number(9).unwrap()).await?
            );
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    let bound: Vec<(Vec<TaskId>, Vec<ProposalId>)> = rows
        .iter()
        .map(|row| (row.tasks.clone(), row.proposals.clone()))
        .collect();
    assert_eq!(
        bound,
        [
            (vec![], vec![]),
            (vec![task], vec![]),
            (vec![], vec![proposal])
        ],
        "each row reads its own bindings once"
    );
    let found = agents::find_worker_process(&mut conn, &rows[2].agent)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.proposals, [proposal]);
    drop(conn);
    let wrong_kind = store
        .write(async |tx| agents::bind_task(tx, lead, task).await)
        .await
        .unwrap_err();
    assert!(
        wrong_kind
            .to_string()
            .contains("worker_tasks_task_worker_only")
    );
    let wrong_kind = store
        .write(async |tx| agents::bind_proposal(tx, task_worker, proposal).await)
        .await
        .unwrap_err();
    assert!(
        wrong_kind
            .to_string()
            .contains("worker_proposals_reviewer_only")
    );
    for change in [
        "UPDATE worker_processes SET role = 'review_lead' WHERE id = 1",
        "UPDATE worker_processes SET session_id = 'other', state = 'working' WHERE id = 1",
        "UPDATE worker_processes SET area_id = NULL WHERE id = 1",
        "DELETE FROM worker_processes WHERE id = 1",
    ] {
        assert!(exec(&store, change).await.is_err(), "{change}");
    }
    let bad_idle = exec(
        &store,
        "UPDATE worker_processes SET state = 'idle' WHERE id = 1",
    )
    .await
    .unwrap_err();
    assert_eq!(
        bad_idle.constraint().as_deref(),
        Some("worker_processes_idle_since_iff_idle")
    );
    assert_eq!(
        agents::task_workers_of_task(store.read(), task)
            .await
            .unwrap(),
        [agents::BoundWorker {
            id: task_worker,
            agent: AgentName::parse("web-worker").unwrap()
        }]
    );
    let (one, two) = (
        TaskId::from_number(1).unwrap(),
        TaskId::from_number(2).unwrap(),
    );
    store
        .write(async |tx| {
            fold_store::tasks::insert_edge(
                tx,
                one,
                two,
                DependencyOrigin::Direct,
                "main",
                Timestamp::from_millis(0).unwrap(),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(recalculate(&store, one).await, TaskStatus::Backlog);
    assert_eq!(
        agents::tasks_awaiting_proposal(store.read(), &[task_worker])
            .await
            .unwrap()[&task_worker],
        0,
        "a Backlog task waits for its prerequisites, not for the worker"
    );
    store
        .write(async |tx| fold_store::tasks::delete_edge(tx, one, two).await)
        .await
        .unwrap();
    assert_eq!(recalculate(&store, one).await, TaskStatus::Todo);
    assert_eq!(
        agents::tasks_awaiting_proposal(store.read(), &[task_worker])
            .await
            .unwrap()[&task_worker],
        1,
        "a ready Todo task waits for the worker"
    );
    exec(
        &store,
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, created_at, updated_at) VALUES (2, 4, 1, 5, 'q', 'integrated', 0, 0)",
    )
    .await
    .unwrap();
    assert_eq!(
        agents::tasks_awaiting_proposal(store.read(), &[task_worker])
            .await
            .unwrap()[&task_worker],
        0,
        "a proposal that integrated before fold looked counts as sent"
    );
    exec(&store, "DELETE FROM proposals WHERE id = 2")
        .await
        .unwrap();
    exec(&store, "UPDATE tasks SET status = 'done' WHERE id = 1")
        .await
        .unwrap();
    assert_eq!(
        agents::tasks_awaiting_proposal(store.read(), &[task_worker])
            .await
            .unwrap()[&task_worker],
        0,
        "a Done task waits for nothing"
    );
    assert_eq!(
        agents::reviewers_of_proposal(store.read(), proposal)
            .await
            .unwrap(),
        [agents::BoundWorker {
            id: reviewer,
            agent: AgentName::parse("review-lead").unwrap()
        }]
    );
    assert_eq!(
        agents::proposals_without_verdict(store.read(), &[reviewer])
            .await
            .unwrap()[&reviewer],
        1
    );
    let both = agents::proposals_without_verdict(store.read(), &[reviewer, lead])
        .await
        .unwrap();
    assert_eq!(
        (both[&reviewer], both[&lead]),
        (1, 0),
        "every asked worker gets a count"
    );
    exec(&store, "DELETE FROM tasks WHERE id = 1")
        .await
        .unwrap();
    assert_eq!(count(&store, "SELECT COUNT(*) FROM worker_tasks").await, 0);
}

#[tokio::test]
async fn a_conflict_alone_does_not_keep_a_task_worker_bound_but_requested_changes_and_failed_checks_do()
 {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0)",
    )
    .await
    .unwrap();
    let task_worker = process(&store, 2, Role::TaskWorker, Some(11), "s2").await;
    let task = TaskId::from_number(1).unwrap();
    store
        .write(async |tx| agents::bind_task(tx, task_worker, task).await)
        .await
        .unwrap();
    for statement in [
        "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 5, 'task', 'ws/t-1', 1, 'active', 0)",
        "INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'author', 0)",
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (2, 4, 1, 5, 'q', 0, 0)",
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 2, 1, 1, 't2', 1, 'author', 5)",
    ] {
        exec(&store, statement).await.unwrap();
    }
    exec(&store, "UPDATE tasks SET status = 'review' WHERE id = 1")
        .await
        .unwrap();
    let awaiting = || async {
        agents::tasks_awaiting_proposal(store.read(), &[task_worker])
            .await
            .unwrap()[&task_worker]
    };
    assert_eq!(
        awaiting().await,
        0,
        "an open proposal without a conflict, failed checks or requested changes is sent"
    );

    exec(&store, "UPDATE proposals SET conflicted = 1 WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(
        awaiting().await,
        0,
        "a conflict goes to the approving reviewer or the review lead, so the author is finished"
    );

    exec(
        &store,
        "INSERT INTO reviews (id, version_id, reviewer_human, verdict, body, created_at) VALUES (1, 1, 'ana', 'request_changes', 'b', 10)",
    )
    .await
    .unwrap();
    assert_eq!(
        awaiting().await,
        1,
        "requested changes keep the author bound, also on a conflicted proposal"
    );

    exec(&store, "UPDATE proposals SET conflicted = 0 WHERE id = 2")
        .await
        .unwrap();
    exec(
        &store,
        "INSERT INTO reviews (id, version_id, reviewer_human, verdict, body, created_at) VALUES (2, 1, 'ana', 'approve', 'b', 20)",
    )
    .await
    .unwrap();
    assert_eq!(awaiting().await, 0, "a later approval ends the request");

    exec(
        &store,
        "UPDATE proposals SET checks_failed = 1 WHERE id = 2",
    )
    .await
    .unwrap();
    assert_eq!(
        awaiting().await,
        1,
        "failed integration checks keep the author bound"
    );
}

#[tokio::test]
async fn the_row_follows_its_process_through_turns_stops_and_restarts() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0)",
    )
    .await
    .unwrap();
    let id = process(&store, 1, Role::AreaLead, Some(11), "s1").await;
    let web = Some(11);
    assert_eq!(
        agents::running_counts(store.read(), Role::AreaLead, web)
            .await
            .unwrap(),
        (1, 1)
    );
    assert_eq!(
        agents::running_counts(store.read(), Role::AreaLead, None)
            .await
            .unwrap(),
        (1, 0)
    );
    assert_eq!(
        agents::running_counts(store.read(), Role::TaskWorker, web)
            .await
            .unwrap(),
        (0, 0),
        "each role counts its own workers"
    );
    let lead = AgentName::parse("web-lead").unwrap();
    store
        .write(async |tx| {
            agents::set_worker_pid(tx, id, Some(42)).await?;
            assert!(agents::mark_worker_working(tx, id).await?);
            agents::set_worker_context(tx, id, Some("sonnet"), Some(900)).await?;
            agents::record_turn(
                tx,
                id,
                TurnTotals {
                    reported_micro_usd: 30,
                    cache_read_tokens: 5,
                    cache_write_tokens: 7,
                    ..TurnTotals::default()
                },
                at(20),
            )
            .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &lead)
        .await
        .unwrap()
        .unwrap();
    drop(conn);
    assert_eq!(row.state, WorkerState::Idle);
    assert_eq!(row.idle_since, Some(at(20)));
    assert_eq!(
        (
            row.turns,
            row.cost_micro_usd,
            row.cache_read_tokens,
            row.cache_write_tokens,
            row.context_tokens
        ),
        (1, 30, 5, 7, 900)
    );
    assert_eq!(row.model.as_deref(), Some("sonnet"));
    assert_eq!(row.pid, Some(42));
    let pid_after_clear = async |pid: u32| {
        store
            .write(async |tx| agents::clear_worker_pid(tx, id, pid).await)
            .await
            .unwrap();
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &lead)
            .await
            .unwrap()
            .unwrap()
            .pid
    };
    assert_eq!(
        pid_after_clear(41).await,
        Some(42),
        "an ended process clears only its own pid"
    );
    assert_eq!(pid_after_clear(42).await, None);
    store
        .write(async |tx| {
            agents::set_worker_state(tx, id, WorkerState::Stopping, at(30)).await?;
            assert!(!agents::mark_worker_working(tx, id).await?);
            agents::record_exit(tx, id, agents::ProcessEnd::Stopped, Some(0), at(31)).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(
        agents::running_counts(store.read(), Role::AreaLead, web)
            .await
            .unwrap(),
        (0, 0)
    );
    store
        .write(async |tx| agents::restart_worker_process(tx, id, at(40)).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, WorkerState::Starting);
    assert_eq!(rows[0].started_at, at(40));
    assert_eq!(
        (rows[0].stopped_at, rows[0].exit_code, rows[0].pid),
        (None, None, None)
    );
    assert_eq!(rows[0].turns, 1, "the totals add up over every process");
}

#[tokio::test]
async fn a_project_has_one_review_lead() {
    let (_dir, store) = seeded().await;
    assert_eq!(agents::review_lead(store.read()).await.unwrap(), None);
    process(&store, 4, Role::ReviewLead, None, "s1").await;
    let lead = agents::review_lead(store.read()).await.unwrap().unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &lead).await.unwrap();
    assert_eq!(row.map(|row| row.role), Some(Role::ReviewLead));
    drop(conn);
    let second = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at) VALUES (5, 'review_lead', 's2', 'starting', 'main', 0)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        second.constraint().as_deref(),
        Some("worker_processes.role")
    );
    process(&store, 5, Role::Reviewer, None, "s3").await;
}

#[tokio::test]
async fn a_new_session_comes_only_with_a_new_start() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0)",
    )
    .await
    .unwrap();
    let task_worker = process(&store, 2, Role::TaskWorker, Some(11), "s2").await;
    store
        .write(async |tx| {
            agents::set_worker_state(tx, task_worker, WorkerState::Working, at(15)).await
        })
        .await
        .unwrap();
    for change in [
        format!("UPDATE worker_processes SET session_id = 's3' WHERE id = {task_worker}"),
        format!(
            "UPDATE worker_processes SET session_id = 's3', state = 'idle', idle_since = 20 WHERE id = {task_worker}"
        ),
    ] {
        let refused = exec(&store, &change).await.unwrap_err();
        assert!(
            refused.to_string().contains("worker_processes_fixed"),
            "{change}"
        );
    }
    exec(
        &store,
        &format!(
            "UPDATE worker_processes SET session_id = 's2b', state = 'starting' WHERE id = {task_worker}"
        ),
    )
    .await
    .expect("a running row moves to starting with a new session");
    store
        .write(async |tx| {
            agents::record_exit(
                tx,
                task_worker,
                agents::ProcessEnd::Failed("mcp_unavailable"),
                Some(1),
                at(30),
            )
            .await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    assert_eq!(rows[0].failed_reason.as_deref(), Some("mcp_unavailable"));
    drop(conn);
    store
        .write(async |tx| agents::refresh_session(tx, task_worker, "s3", at(40)).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    assert_eq!(
        rows[0].failed_reason, None,
        "a new start forgets the failure"
    );
    let refused = exec(
        &store,
        &format!("UPDATE worker_processes SET failed_reason = 'exited' WHERE id = {task_worker}"),
    )
    .await
    .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("worker_processes_failed_reason_only_failed"),
        "{refused}"
    );
    assert_eq!(rows[0].session_id, "s3");
    assert_eq!(rows[0].state, WorkerState::Starting);
    assert_eq!(rows[0].started_at, at(40));
    assert_eq!((rows[0].stopped_at, rows[0].exit_code), (None, None));
    for column in ["agent_id = 3", "started_by = 'main'", "role = 'area_lead'"] {
        let change = format!("UPDATE worker_processes SET {column} WHERE id = {task_worker}");
        let refused = exec(&store, &change).await.unwrap_err();
        assert!(
            refused.to_string().contains("worker_processes_fixed"),
            "{change}"
        );
    }
}

/// Workers stored with the role name `task_coder`, one stopped and one running, with a binding of each kind and a permission question on that worker.
const OLD_WORKERS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'web-coder', 0), (3, 'batch-reviewer', 0), (4, 'author', 0), (5, 'web-coder-2', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (4, 4, 'author', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (1, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, lead_agent_id, created_by, created_at) VALUES (1, 'web', 1, 1, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 2, 4, 'p', 0, 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since, turns) VALUES (1, 1, 'area_lead', 1, 's1', 'working', 'main', 10, NULL, NULL, 0), (2, 2, 'task_coder', 1, 's2', 'stopped', 'web-lead', 10, 20, NULL, 7), (3, 3, 'batch_reviewer', NULL, 's3', 'idle', 'review-lead', 10, NULL, 30, 0), (4, 5, 'task_coder', 1, 's5', 'working', 'web-lead', 15, NULL, NULL, 2);
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (2, 1), (4, 2);
INSERT INTO worker_proposals (worker_process_id, proposal_id) VALUES (3, 1);
INSERT INTO worker_permission_questions (id, number, kind, worker_process_id, session_id, request_id, tool, input, created_at) VALUES (1, 1, 'tool', 2, 's2', 'r1', 'Bash', '{}', 0);
";

#[tokio::test]
async fn a_stored_task_coder_becomes_a_task_worker_and_keeps_its_rows() {
    use sqlx::Connection;
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let rename = before
        .migrations
        .iter()
        .position(|migration| migration.description == "task workers")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..rename].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(OLD_WORKERS).execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let roles: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, role FROM worker_processes ORDER BY id")
            .fetch_all(store.read())
            .await
            .unwrap();
    assert_eq!(
        roles,
        [
            (1, "area_lead".to_owned()),
            (2, "task_worker".to_owned()),
            (3, "reviewer".to_owned()),
            (4, "task_worker".to_owned())
        ]
    );
    let mut read = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut read, &AgentName::parse("web-coder").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.role, row.state, row.turns),
        (Role::TaskWorker, WorkerState::Stopped, 7)
    );
    let running = agents::find_worker_process(&mut read, &AgentName::parse("web-coder-2").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (running.role, running.state, running.turns),
        (Role::TaskWorker, WorkerState::Working, 2)
    );
    drop(read);
    assert_eq!(
        count(
            &store,
            "SELECT (SELECT COUNT(*) FROM worker_tasks WHERE worker_process_id IN (2, 4)) + (SELECT COUNT(*) FROM worker_proposals WHERE worker_process_id = 3) + (SELECT COUNT(*) FROM worker_permission_questions WHERE worker_process_id = 2)"
        )
        .await,
        4
    );
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert!(broken.is_empty());

    exec(&store, "INSERT INTO agents (id, name, created_at) VALUES (9, 'late', 0), (10, 'review-lead', 0), (11, 'review-lead-2', 0)")
        .await
        .unwrap();
    let old_role = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, area_id, session_id, state, started_by, started_at) VALUES (9, 'task_coder', 1, 's9', 'working', 'web-lead', 40)",
    )
    .await
    .unwrap_err();
    assert!(
        old_role
            .to_string()
            .contains("worker_processes_role_values"),
        "{old_role}"
    );
    let lead_binding = exec(
        &store,
        "INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (1, 2)",
    )
    .await
    .unwrap_err();
    assert!(
        lead_binding
            .to_string()
            .contains("worker_tasks_task_worker_only")
    );
    exec(
        &store,
        "INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (2, 2)",
    )
    .await
    .unwrap();
    let moved = exec(
        &store,
        "UPDATE worker_processes SET role = 'area_lead' WHERE id = 2",
    )
    .await
    .unwrap_err();
    assert!(moved.to_string().contains("worker_processes_fixed"));
    let deleted = exec(&store, "DELETE FROM worker_processes WHERE id = 3")
        .await
        .unwrap_err();
    assert!(deleted.to_string().contains("keeps every worker"));
    let lead = "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at) VALUES (10, 'review_lead', 's10', 'working', 'main', 40)";
    exec(&store, lead).await.unwrap();
    let second_lead = exec(
        &store,
        &lead.replace("(10,", "(11,").replace("'s10'", "'s11'"),
    )
    .await
    .unwrap_err();
    assert!(second_lead.to_string().contains("UNIQUE"), "{second_lead}");
}

/// A reviewer stored with the role name `batch_reviewer`, bound to a proposal, beside a task worker.
const BATCH_REVIEWERS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-worker', 0), (2, 'batch-reviewer', 0), (3, 'author', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (3, 3, 'author', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (1, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (1, 'web', 1, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 3, 'p', 0, 0), (2, 2, 2, 3, 'q', 0, 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since, turns) VALUES (1, 1, 'task_worker', 1, 's1', 'stopped', 'web-lead', 10, 20, NULL, 3), (2, 2, 'batch_reviewer', NULL, 's2', 'idle', 'review-lead', 10, NULL, 30, 4);
INSERT INTO worker_proposals (worker_process_id, proposal_id) VALUES (2, 1);
";

#[tokio::test]
async fn a_stored_batch_reviewer_becomes_a_reviewer_and_keeps_its_rows() {
    use sqlx::Connection;
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let rename = before
        .migrations
        .iter()
        .position(|migration| migration.description == "reviewer role")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..rename].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(BATCH_REVIEWERS)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut read = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut read, &AgentName::parse("batch-reviewer").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.role, row.state, row.turns),
        (Role::Reviewer, WorkerState::Idle, 4)
    );
    assert_eq!(row.proposals.len(), 1);
    drop(read);
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert!(broken.is_empty());

    exec(
        &store,
        "INSERT INTO agents (id, name, created_at) VALUES (9, 'late', 0)",
    )
    .await
    .unwrap();
    let old_role = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at) VALUES (9, 'batch_reviewer', 's9', 'working', 'review-lead', 40)",
    )
    .await
    .unwrap_err();
    assert!(
        old_role
            .to_string()
            .contains("worker_processes_role_values"),
        "{old_role}"
    );
    let task_binding = exec(
        &store,
        "INSERT INTO worker_proposals (worker_process_id, proposal_id) VALUES (1, 2)",
    )
    .await
    .unwrap_err();
    assert!(
        task_binding
            .to_string()
            .contains("worker_proposals_reviewer_only")
    );
    exec(
        &store,
        "INSERT INTO worker_proposals (worker_process_id, proposal_id) VALUES (2, 2)",
    )
    .await
    .unwrap();
    let moved = exec(
        &store,
        "UPDATE worker_processes SET role = 'task_worker' WHERE id = 2",
    )
    .await
    .unwrap_err();
    assert!(moved.to_string().contains("worker_processes_fixed"));
}

#[tokio::test]
async fn a_stop_lives_with_its_error_and_never_counts_as_unreachable() {
    use fold_core::recovery::TurnStop;
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let row = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap()
    };
    let failed = async |stop: Option<TurnStop>| {
        store
            .write(async |tx| {
                agents::record_turn_error(tx, lead, "stopped", false, stop, at(20)).await
            })
            .await
            .unwrap()
    };
    assert_eq!(failed(None).await, Some(1));
    assert_eq!(
        failed(Some(TurnStop::CostCap)).await,
        Some(0),
        "a stop is no turn that cannot reach the model"
    );
    assert_eq!(row().await.stop, Some(TurnStop::CostCap));
    assert_eq!(failed(Some(TurnStop::ContextExhausted)).await, Some(0));
    assert_eq!(row().await.stop, Some(TurnStop::ContextExhausted));
    assert_eq!(failed(None).await, Some(1));
    assert_eq!(
        row().await.stop,
        None,
        "a later failure of another kind ends it"
    );
    failed(Some(TurnStop::CostCap)).await;
    store
        .write(async |tx| agents::clear_turn_error(tx, lead).await)
        .await
        .unwrap();
    assert_eq!(row().await.stop, None);
    // A new session has an empty context, which ends a full one; a spend limit is the account's and stays.
    for (stop, kept) in [
        (TurnStop::ContextExhausted, None),
        (TurnStop::CostCap, Some(TurnStop::CostCap)),
    ] {
        failed(Some(stop)).await;
        store
            .write(async |tx| agents::refresh_session(tx, lead, &format!("{stop:?}"), at(30)).await)
            .await
            .unwrap();
        assert_eq!(row().await.stop, kept, "{stop:?}");
    }
    store
        .write(async |tx| agents::clear_turn_error(tx, lead).await)
        .await
        .unwrap();
    let orphan = exec(
        &store,
        "UPDATE worker_processes SET stop_reason = 'cost_cap' WHERE last_error IS NULL",
    )
    .await
    .unwrap_err();
    assert!(
        orphan.to_string().contains("worker_processes_stop_reason"),
        "a stop needs its error: {orphan}"
    );
}

#[tokio::test]
async fn a_failed_turn_keeps_its_error_until_a_turn_ends_without_one() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let row = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap()
    };
    let failed = async |error: &'static str, reached: bool, now: i64| {
        store
            .write(async |tx| {
                agents::record_turn_error(tx, lead, error, reached, None, at(now)).await
            })
            .await
            .unwrap()
    };
    assert_eq!(
        (row().await.last_error, row().await.failed_turns),
        (None, 0)
    );
    assert_eq!(failed("Not signed in", false, 20).await, Some(1));
    assert_eq!(failed("Not signed in", false, 30).await, Some(2));
    let kept = row().await;
    assert_eq!(kept.last_error.as_deref(), Some("Not signed in"));
    assert_eq!((kept.last_error_at, kept.failed_turns), (Some(at(30)), 2));
    assert_eq!(
        failed("Reached max turns", true, 40).await,
        Some(0),
        "a turn that reached the model starts the count again"
    );
    assert_eq!(row().await.last_error.as_deref(), Some("Reached max turns"));
    store
        .write(async |tx| agents::clear_turn_error(tx, lead).await)
        .await
        .unwrap();
    let cleared = row().await;
    assert_eq!(
        (
            cleared.last_error,
            cleared.last_error_at,
            cleared.failed_turns
        ),
        (None, None, 0)
    );
    store
        .write(async |tx| agents::set_worker_state(tx, lead, WorkerState::Stopping, at(50)).await)
        .await
        .unwrap();
    assert_eq!(
        failed("interrupted", false, 60).await,
        None,
        "the interrupt of a stop counts no failed turn"
    );
    store
        .write(async |tx| agents::set_exit_error(tx, lead, "fatal: no access", at(70)).await)
        .await
        .unwrap();
    let exited = row().await;
    assert_eq!(exited.last_error.as_deref(), Some("fatal: no access"));
    assert_eq!(exited.last_error_at, Some(at(70)));
    for change in [
        format!("UPDATE worker_processes SET last_error = '' WHERE id = {lead}"),
        format!(
            "UPDATE worker_processes SET last_error = '{}' WHERE id = {lead}",
            "a".repeat(1001)
        ),
        format!("UPDATE worker_processes SET last_error_at = NULL WHERE id = {lead}"),
        format!("UPDATE worker_processes SET failed_turns = -1 WHERE id = {lead}"),
    ] {
        assert!(exec(&store, &change).await.is_err(), "{change}");
    }
}

#[tokio::test]
async fn a_turn_that_waits_keeps_its_start_counts_its_tries_and_counts_no_failed_turn() {
    use fold_core::turn_waits::{LimitKind, TurnWait, WaitGroup, WaitReason};
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let row = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap()
    };
    let waited = async |wait: TurnWait, now: i64| {
        store
            .write(async |tx| {
                agents::record_turn_wait(
                    tx,
                    lead,
                    "API Error: no route",
                    &wait,
                    &AccountName::default_account(),
                    at(now),
                )
                .await
            })
            .await
            .unwrap()
    };
    let weekly = TurnWait::UsageLimit {
        kind: LimitKind::Weekly,
        reset: Some("Mon 12:00am".to_owned()),
        resets_at: None,
    };
    assert_eq!(waited(TurnWait::Network, 20).await, Some(true));
    assert_eq!(waited(TurnWait::Network, 30).await, Some(false));
    let again = row().await;
    let wait = again.wait.clone().unwrap();
    assert_eq!(
        (
            wait.reason,
            wait.limit,
            wait.since,
            wait.tried_at,
            wait.tries
        ),
        (WaitReason::Network, None, at(20), at(30), 1)
    );
    assert_eq!(wait.account, None, "only a login wait names an account");
    assert_eq!(again.failed_turns, 0);
    assert_eq!(again.last_error_at, Some(at(30)));
    assert_eq!(
        waited(weekly.clone(), 25).await,
        Some(true),
        "another cause starts a new wait, also on a clock that stepped back"
    );
    let limit = row().await.wait.unwrap();
    assert_eq!(
        (
            limit.group(),
            limit.since,
            limit.tries,
            limit.reset.as_deref()
        ),
        (
            WaitGroup::limit(LimitKind::Weekly),
            at(25),
            0,
            Some("Mon 12:00am")
        )
    );
    assert_eq!(
        store
            .write(async |tx| agents::clear_turn_wait(tx, lead).await)
            .await
            .unwrap(),
        Some(WaitGroup::limit(LimitKind::Weekly))
    );
    assert_eq!(row().await.wait, None);
    assert_eq!(
        store
            .write(async |tx| agents::clear_turn_wait(tx, lead).await)
            .await
            .unwrap(),
        None
    );
    store
        .write(async |tx| agents::set_worker_state(tx, lead, WorkerState::Stopping, at(50)).await)
        .await
        .unwrap();
    assert_eq!(
        waited(TurnWait::Network, 60).await,
        None,
        "a stopping row is left as it is"
    );
    assert_eq!(row().await.wait, None);
    for change in [
        format!(
            "UPDATE worker_processes SET wait_reason = 'tired', wait_since = 1, wait_tried_at = 1 WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'network', wait_since = 1, wait_tried_at = 1, wait_limit = 'weekly' WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'usage_limit', wait_since = 1, wait_tried_at = 1 WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'network', wait_tried_at = 1 WHERE id = {lead}"
        ),
        format!("UPDATE worker_processes SET wait_tries = 2 WHERE id = {lead}"),
        format!("UPDATE worker_processes SET wait_reset = 'Mon' WHERE id = {lead}"),
    ] {
        assert!(exec(&store, &change).await.is_err(), "{change}");
    }
}

#[tokio::test]
async fn a_refused_login_waits_without_a_limit_and_another_cause_starts_a_new_wait() {
    use fold_core::turn_waits::{TurnWait, WaitGroup, WaitReason};
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let row = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap()
    };
    let waited_on = async |wait: TurnWait, account: &str, now: i64| {
        let account = AccountName::parse(account).unwrap();
        store
            .write(async |tx| {
                agents::record_turn_wait(
                    tx,
                    lead,
                    "Invalid API key · Please run /login",
                    &wait,
                    &account,
                    at(now),
                )
                .await
            })
            .await
            .unwrap()
    };
    let waited = async |wait: TurnWait, now: i64| waited_on(wait, "work-a", now).await;
    for _ in 0..3 {
        store
            .write(async |tx| {
                agents::record_turn_error(tx, lead, "API Error: 529", false, None, at(5)).await
            })
            .await
            .unwrap();
    }
    assert_eq!(row().await.failed_turns, 3);
    assert_eq!(waited(TurnWait::Login, 10).await, Some(true));
    assert_eq!(
        row().await.failed_turns,
        0,
        "a wait ends the run of failed turns, so the worker is not one that cannot reach the model"
    );
    assert_eq!(waited(TurnWait::Login, 20).await, Some(false));
    let wait = row().await.wait.unwrap();
    assert_eq!(
        (wait.reason, wait.limit, wait.since, wait.tries, wait.reset),
        (WaitReason::Login, None, at(10), 1, None)
    );
    assert_eq!(
        wait.account.as_ref().map(AccountName::as_str),
        Some("work-a")
    );
    assert_eq!(
        waited_on(TurnWait::Login, "default", 25).await,
        Some(false),
        "a refusal on another account goes on with the same wait"
    );
    let wait = row().await.wait.unwrap();
    assert_eq!(
        (wait.since, wait.account.as_ref().map(AccountName::as_str)),
        (at(10), Some("default")),
        "and names the newest refused account"
    );
    assert_eq!(waited(TurnWait::Network, 30).await, Some(true));
    let network = row().await.wait.unwrap();
    assert_eq!(network.group(), WaitGroup::NETWORK);
    assert_eq!(network.account, None);
    assert_eq!(waited(TurnWait::Login, 40).await, Some(true));
    assert_eq!(
        store
            .write(async |tx| agents::clear_turn_wait(tx, lead).await)
            .await
            .unwrap(),
        Some(WaitGroup::LOGIN)
    );
    assert_eq!(row().await.wait, None);
    for change in [
        format!(
            "UPDATE worker_processes SET wait_reason = 'login', wait_since = 1, wait_tried_at = 1, wait_limit = 'weekly' WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'login', wait_since = 1, wait_tried_at = 1, wait_reset = 'Mon' WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'login', wait_since = 1, wait_tried_at = 1, wait_account = NULL WHERE id = {lead}"
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'login', wait_since = 1, wait_tried_at = 1, wait_account = '{}' WHERE id = {lead}",
            "a".repeat(33)
        ),
        format!(
            "UPDATE worker_processes SET wait_reason = 'network', wait_since = 1, wait_tried_at = 1, wait_account = 'work-a' WHERE id = {lead}"
        ),
    ] {
        assert!(exec(&store, &change).await.is_err(), "{change}");
    }
}

#[tokio::test]
async fn a_park_needs_its_agent_its_reason_and_an_ended_row() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let parked = |fields: &str| format!("UPDATE worker_processes SET {fields} WHERE id = {lead}");
    assert!(
        exec(
            &store,
            &parked("parked_by = agent_id, parked_for = 'my go', parked_at = 1")
        )
        .await
        .is_err(),
        "a running row is never parked"
    );
    store
        .write(async |tx| agents::set_worker_state(tx, lead, WorkerState::Stopped, at(50)).await)
        .await
        .unwrap();
    for fields in [
        "parked_by = agent_id, parked_for = NULL, parked_at = 1",
        "parked_by = agent_id, parked_for = '', parked_at = 1",
        "parked_by = NULL, parked_for = 'my go', parked_at = 1",
        "parked_by = agent_id, parked_for = 'my go', parked_at = NULL",
    ] {
        assert!(exec(&store, &parked(fields)).await.is_err(), "{fields}");
    }
    exec(
        &store,
        &parked("parked_by = agent_id, parked_for = 'my go', parked_at = 1"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_made_up_model_is_forgotten_and_a_real_one_kept() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::ReviewLead, None, "s1").await;
    let model = async |set: &str| {
        exec(
            &store,
            &format!("UPDATE worker_processes SET model = {set} WHERE id = {lead}"),
        )
        .await
        .unwrap();
        store
            .write(async |tx| agents::forget_made_up_model(tx, lead).await)
            .await
            .unwrap();
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap()
            .model
    };
    assert_eq!(model("'<synthetic>'").await, None);
    assert_eq!(model("'opus'").await.as_deref(), Some("opus"));
    assert_eq!(model("NULL").await, None);
}

/// A project from before the area main: a plain label `main` on an open task, a Done task and a task with a mark of its own.
const PLAIN_MAIN_LABEL: &str = "
INSERT INTO labels (id, name, color, created_at) VALUES (1, 'ui', 'sage', 0), (2, 'main', 'gold', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status) VALUES (1, 1, 'notes', 'fold', 0, 0, 'todo'), (2, 2, 'old', 'fold', 0, 0, 'done'), (3, 3, 'checks', 'fold', 0, 0, 'todo'), (4, 4, 'ui', 'fold', 0, 0, 'todo');
UPDATE tasks SET human_review = 1, human_review_reason = 'billing', human_review_set_by = 'human:ana' WHERE id = 3;
INSERT INTO task_labels (task_id, label_id) VALUES (1, 2), (2, 2), (3, 2), (4, 1);
";

/// A project folder whose database has every migration before the area main and then `seed`.
#[cfg(test)]
async fn before_main_area(seed: &'static str) -> (tempfile::TempDir, fold_core::ProjectPaths) {
    use sqlx::Connection;
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let area = before
        .migrations
        .iter()
        .position(|migration| migration.description == "main area")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..area].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(seed).execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();
    (dir, paths)
}

#[tokio::test]
async fn a_plain_label_main_becomes_the_label_of_the_area_and_its_open_tasks_get_the_mark() {
    let (_dir, paths) = before_main_area(PLAIN_MAIN_LABEL).await;
    let store = Store::open_project(&paths).await.unwrap();
    let main = agents::find_area(store.read(), &fold_core::AreaName::main())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(main.label, fold_core::LabelName::main());
    assert_eq!(count(&store, "SELECT COUNT(*) FROM labels").await, 2);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM labels WHERE name = 'main' AND color = 'gold'"
        )
        .await,
        1
    );
    let marks: Vec<(i64, i64, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT number, human_review, human_review_reason, human_review_set_by FROM tasks ORDER BY number",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    let reason = Some(fold_core::policy::MAIN_AREA_REASON.to_owned());
    let fold = Some("fold".to_owned());
    assert_eq!(
        marks,
        [
            (1, 1, reason, fold),
            (2, 0, None, None),
            (
                3,
                1,
                Some("billing".to_owned()),
                Some("human:ana".to_owned())
            ),
            (4, 0, None, None),
        ]
    );
}

#[tokio::test]
async fn an_area_of_the_project_that_holds_the_name_or_label_main_stops_the_migration() {
    let cases = [
        (
            "INSERT INTO labels (id, name, color, created_at) VALUES (1, 'main', 'gold', 0);
             INSERT INTO areas (name, label_id, created_by, created_at) VALUES ('core', 1, 'fold', 0);",
            "Rename the label main",
        ),
        (
            "INSERT INTO labels (id, name, color, created_at) VALUES (1, 'core', 'gold', 0);
             INSERT INTO areas (name, label_id, created_by, created_at) VALUES ('main', 1, 'fold', 0);",
            "define that area under another name",
        ),
        (
            "INSERT INTO labels (id, name, color, created_at) VALUES (1, 'main', 'gold', 0);
             INSERT INTO areas (name, label_id, created_by, created_at, model) VALUES ('main', 1, 'fold', 0, 'opus');",
            "a lead or a profile",
        ),
    ];
    for (seed, fix) in cases {
        let (_dir, paths) = before_main_area(seed).await;
        let error = Store::open_project(&paths).await.unwrap_err();
        let shown = format!("{error:?}");
        assert!(shown.contains("main_area_conflict"), "{shown}");
        assert!(shown.contains(fix), "{shown}");
    }
    let (_dir, paths) = before_main_area(
        "INSERT INTO labels (id, name, color, created_at) VALUES (1, 'main', 'gold', 0);
         INSERT INTO areas (name, label_id, created_by, created_at) VALUES ('main', 1, 'fold', 0);",
    )
    .await;
    let store = Store::open_project(&paths).await.unwrap();
    let main = agents::find_area(store.read(), &fold_core::AreaName::main())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(main.label, fold_core::LabelName::main());
    assert_eq!(count(&store, "SELECT COUNT(*) FROM areas").await, 1);
}

/// A failed lead with every column the table gained after the reviewer role, with a turn and an earlier session.
const BEFORE_MAIN: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'review-lead', 0), (2, 'main', 0), (3, 'other', 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, turns, failed_reason, last_error, last_error_at, failed_turns, session_cost_micro_usd) VALUES (1, 1, 'review_lead', NULL, 's1', 'failed', 'main', 10, 20, 2, 'exited', 'boom', 15, 1, 700);
INSERT INTO worker_turns (worker_process_id, role, area_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES (1, 'review_lead', NULL, 700, 1, 2, 3, 4, 0, 0, 12);
INSERT INTO worker_previous_sessions (worker_process_id, session_id, reason, ended_at) VALUES (1, 's0', 'handoff', 9);
";

#[tokio::test]
async fn the_supervised_main_has_no_area_and_a_project_has_one_and_old_rows_stay() {
    use sqlx::Connection;
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let main = before
        .migrations
        .iter()
        .position(|migration| migration.description == "supervised main")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..main].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(BEFORE_MAIN).execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut read = store.read().acquire().await.unwrap();
    let lead = agents::find_worker_process(&mut read, &AgentName::parse("review-lead").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            lead.role,
            lead.state,
            lead.turns,
            lead.failed_reason.as_deref()
        ),
        (Role::ReviewLead, WorkerState::Failed, 2, Some("exited"))
    );
    assert_eq!(lead.last_error.as_deref(), Some("boom"));
    assert_eq!(lead.failed_turns, 1);
    drop(read);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_previous_sessions").await,
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT session_cost_micro_usd FROM worker_processes WHERE id = 1"
        )
        .await,
        700
    );
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert!(broken.is_empty());
    assert_eq!(count(&store, "SELECT COUNT(*) FROM worker_turns").await, 1);

    let in_area = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, area_id, session_id, state, started_by, started_at) VALUES (2, 'main', 1, 's2', 'starting', 'fold', 30)",
    )
    .await
    .unwrap_err();
    assert!(
        in_area
            .to_string()
            .contains("worker_processes_area_of_role"),
        "{in_area}"
    );
    process(&store, 2, Role::Main, None, "s2").await;
    let mut read = store.read().acquire().await.unwrap();
    let main = agents::find_worker_process(&mut read, &AgentName::parse("main").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((main.role, main.area), (Role::Main, None));
    drop(read);
    let second = exec(
        &store,
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at) VALUES (3, 'main', 's3', 'starting', 'fold', 30)",
    )
    .await
    .unwrap_err();
    assert!(second.to_string().contains("UNIQUE"), "{second}");
    let deleted = exec(&store, "DELETE FROM worker_processes WHERE id = 1")
        .await
        .unwrap_err();
    assert!(deleted.to_string().contains("keeps every worker"));
    let moved = exec(
        &store,
        "UPDATE worker_processes SET role = 'main' WHERE id = 1",
    )
    .await
    .unwrap_err();
    assert!(moved.to_string().contains("worker_processes_fixed"));
}

#[tokio::test]
async fn a_wait_stored_before_the_login_waits_keeps_every_field() {
    use fold_core::turn_waits::{LimitKind, WaitReason};
    use sqlx::Connection;
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let login = before
        .migrations
        .iter()
        .position(|migration| migration.description == "worker login waits")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..login].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'review-lead', 0), (2, 'web-lead', 0);
         INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at, idle_since, last_error, last_error_at, wait_reason, wait_limit, wait_since, wait_tried_at, wait_tries, wait_reset, wait_resets_at)
         VALUES (1, 1, 'review_lead', 's1', 'idle', 'main', 10, 10, 'You''ve hit your weekly limit', 20, 'usage_limit', 'weekly', 20, 30, 2, 'Mon 12:00am', 40),
                (2, 2, 'main', 's2', 'idle', 'main', 10, 10, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut read = store.read().acquire().await.unwrap();
    let lead = agents::find_worker_process(&mut read, &AgentName::parse("review-lead").unwrap())
        .await
        .unwrap()
        .unwrap();
    let wait = lead.wait.unwrap();
    assert_eq!(
        (
            wait.reason,
            wait.limit,
            wait.since,
            wait.tried_at,
            wait.tries,
            wait.reset.as_deref(),
            wait.resets_at
        ),
        (
            WaitReason::UsageLimit,
            Some(LimitKind::Weekly),
            at(20),
            at(30),
            2,
            Some("Mon 12:00am"),
            Some(at(40))
        )
    );
    let other = agents::find_worker_process(&mut read, &AgentName::parse("web-lead").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other.wait, None);
}

#[tokio::test]
async fn a_refused_login_keeps_its_newest_refusal_until_it_is_cleared() {
    let (_dir, store) = seeded().await;
    let work_a = AccountName::parse("work-a").unwrap();
    let default = AccountName::default_account();
    for (account, now) in [(&work_a, 20), (&work_a, 10), (&default, 15)] {
        store
            .write(async |tx| agents::record_refused_login(tx, account, at(now)).await)
            .await
            .unwrap();
    }
    assert_eq!(
        agents::refused_logins(store.read()).await.unwrap(),
        [(default.clone(), at(15)), (work_a.clone(), at(20))],
        "the newest refusal of each account, even after an older one is recorded"
    );
    store
        .write(async |tx| agents::clear_refused_login(tx, &work_a).await)
        .await
        .unwrap();
    assert_eq!(
        agents::refused_logins(store.read()).await.unwrap(),
        [(default, at(15))]
    );
    let long = "a".repeat(33);
    assert!(
        exec(
            &store,
            &format!("INSERT INTO refused_logins (account, refused_at) VALUES ('{long}', 1)")
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_reviewer_gets_each_area_of_its_proposals_once_in_name_order_without_main() {
    let (_dir, store) = seeded().await;
    for statement in [
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0), (12, 'api', 12, 'main', 0)",
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (3, 3, 'three', 'fold', 0, 0), (4, 4, 'four', 'fold', 0, 0)",
        "INSERT INTO task_labels (task_id, label_id) VALUES (2, 12), (3, 11), (4, (SELECT id FROM labels WHERE name = 'main'))",
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (2, 4, 1, 5, 'p', 0, 0), (3, 5, 3, 5, 'p', 0, 0), (4, 6, 4, 5, 'p', 0, 0)",
    ] {
        exec(&store, statement).await.unwrap();
    }
    let reviewer = process(&store, 4, Role::Reviewer, None, "s4").await;
    let other = process(&store, 3, Role::Reviewer, None, "s3").await;
    let none = agents::areas_of_bound_proposals(store.read(), reviewer)
        .await
        .unwrap();
    assert!(none.is_empty());
    store
        .write(async |tx| {
            for number in [4, 3, 5, 6] {
                agents::bind_proposal(tx, reviewer, ProposalId::from_number(number).unwrap())
                    .await?;
            }
            agents::bind_proposal(tx, other, ProposalId::from_number(4).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    let names = |areas: Vec<fold_core::AreaName>| {
        areas
            .iter()
            .map(|area| area.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(
            agents::areas_of_bound_proposals(store.read(), reviewer)
                .await
                .unwrap()
        ),
        ["api", "web"]
    );
    assert_eq!(
        names(
            agents::areas_of_bound_proposals(store.read(), other)
                .await
                .unwrap()
        ),
        ["web"]
    );
}

#[tokio::test]
async fn the_message_directory_lists_each_area_with_its_lead() {
    let (_dir, store) = seeded().await;
    let (web, api) = (
        fold_core::AreaName::parse("web").unwrap(),
        fold_core::AreaName::parse("api").unwrap(),
    );
    store
        .write(async |tx| {
            let led = agents::insert_area(tx, &web, 11, "main", at(1)).await?;
            agents::insert_area(tx, &api, 12, "main", at(1)).await?;
            agents::set_area_lead(tx, led, 1).await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let directory = fold_store::messages::directory(&mut conn, Vec::new())
        .await
        .unwrap();
    let lead_of = |area: &fold_core::AreaName| {
        directory
            .areas
            .iter()
            .find(|listed| &listed.name == area)
            .map(|listed| listed.lead.clone())
    };
    assert_eq!(
        lead_of(&web),
        Some(Some(AgentName::parse("web-lead").unwrap()))
    );
    assert_eq!(lead_of(&api), Some(None));
}
