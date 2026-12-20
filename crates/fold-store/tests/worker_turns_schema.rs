use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::context_size::{CacheWrites, TurnContext, TurnContextFacts};
use fold_core::cost::{
    HelperModel, HelperReports, HelperStatus, HelperUsage, LONG_SLOT_MILLIS,
    SHORT_SLOT_MILLIS as SLOT_MILLIS, Tokens, TurnModel, TurnPhase,
};
use fold_core::{AgentName, GoalId, MilestoneId, ProposalId, Role, TaskId, Timestamp, WorkerState};
use fold_store::Store;
use fold_store::agents::{self, CostSlot, CostTotals, NewWorkerProcess, TurnTotals, routes};
use fold_store::tasks;

use crate::common::{before_migration, count, exec, open};

const ASTRA: &str = "openai-codex/gpt-6.3-astra";

const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'web-worker', 0), (3, 'reviewer-1', 0), (4, 'author', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (2, 2, 'web-worker', 0), (3, 3, 'reviewer-1', 0), (4, 4, 'author', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (21, 'web', 11, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0), (3, 3, 'three', 'fold', 0, 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 4, 2, 4, 'p', 0, 0), (2, 5, 3, 4, 'q', 0, 0);
";

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for statement in ROWS.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    (dir, store)
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
async fn process(store: &Store, agent_id: i64, role: Role, area_id: Option<i64>) -> i64 {
    let session = format!("s-{agent_id}");
    store
        .write(async |tx| {
            agents::insert_worker_process(
                tx,
                &NewWorkerProcess {
                    agent_id,
                    role,
                    area_id,
                    model: Some("sonnet"),
                    session_id: &session,
                    started_by: "human:ana",
                    now: at(10),
                },
            )
            .await
        })
        .await
        .unwrap()
}

/// Ends a turn of row `id` whose process reports the session's running total `total`.
#[cfg(test)]
async fn turn(store: &Store, id: i64, total: u64, millis: i64) {
    store
        .write(async |tx| {
            agents::mark_worker_working(tx, id).await?;
            agents::record_turn(
                tx,
                id,
                TurnTotals {
                    reported_micro_usd: total,
                    input_tokens: 3,
                    output_tokens: 4,
                    cache_read_tokens: 5,
                    cache_write_tokens: 6,
                    cost_reported: true,
                    tokens_reported: true,
                    ..TurnTotals::default()
                },
                at(millis),
            )
            .await
        })
        .await
        .unwrap();
}

/// The subject of each stored turn of row `id` as `(task number, proposal number)`, oldest first.
#[cfg(test)]
async fn subjects(store: &Store, id: i64) -> Vec<(Option<i64>, Option<i64>)> {
    sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        "SELECT t.number, p.number FROM worker_turns x
         LEFT JOIN tasks t ON t.id = x.task_id LEFT JOIN proposals p ON p.id = x.proposal_id
         WHERE x.worker_process_id = ? ORDER BY x.id",
    )
    .bind(id)
    .fetch_all(store.read())
    .await
    .unwrap()
}

#[tokio::test]
async fn historical_zeroes_and_launches_are_not_guessed_during_upgrade() {
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "turn measurements").await;
    sqlx::raw_sql(
        "INSERT INTO agents(id,name,created_at) VALUES(1,'review-lead',0);
         INSERT INTO worker_processes(id,agent_id,role,session_id,state,started_by,started_at)
           VALUES(1,1,'review_lead','session','starting','human:ana',0);
         INSERT INTO worker_session_routes(worker_process_id,session_id,started_at,account)
           VALUES(1,'session',0,'default');
         INSERT INTO worker_turns(worker_process_id,role,cost_micro_usd,input_tokens,output_tokens,
                                  cache_read_tokens,cache_write_tokens,failed,interrupted,created_at)
           VALUES(1,'review_lead',20,10,0,0,0,0,0,1),(1,'review_lead',0,0,0,0,0,0,0,2);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);
    let store = Store::open_project(&paths).await.unwrap();
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    let group = &groups[0];
    assert_eq!((group.turns, group.cost_micro_usd), (2, 20));
    assert_eq!(group.coverage.cost_reports, 1);
    assert_eq!(group.coverage.token_reports, 1);
    assert_eq!(group.coverage.runtime, None);
    assert_eq!(group.coverage.phase, TurnPhase::Unknown);
    assert_eq!(group.coverage.owner, None);
}

#[tokio::test]
async fn a_group_adds_up_the_model_calls_of_the_turns_that_reported_them() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    for (millis, model_calls) in [
        (1_000_i64, Some(3)),
        (2_000, None),
        (3_000, Some(2)),
        (4_000, Some(0)),
    ] {
        store
            .write(async |tx| {
                agents::mark_worker_working(tx, lead).await?;
                agents::record_turn(
                    tx,
                    lead,
                    TurnTotals {
                        reported_micro_usd: millis.unsigned_abs(),
                        cost_reported: true,
                        tokens_reported: true,
                        model_calls,
                        ..TurnTotals::default()
                    },
                    at(millis),
                )
                .await
            })
            .await
            .unwrap();
    }
    let stored = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT model_calls FROM worker_turns WHERE worker_process_id = ? ORDER BY id",
    )
    .bind(lead)
    .fetch_all(store.read())
    .await
    .unwrap();
    // A count of no request is no count of answered requests.
    assert_eq!(stored, [Some(3), None, Some(2), None]);
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].turns, 4);
    assert_eq!(
        (
            groups[0].coverage.call_reports,
            groups[0].coverage.model_calls
        ),
        (2, 5)
    );
}

#[tokio::test]
async fn each_turn_appends_the_cost_it_added_and_the_row_keeps_its_totals() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    turn(&store, lead, 300, 1_000).await;
    turn(&store, lead, 450, 2_000).await;
    turn(&store, lead, 450, 3_000).await;
    // A process whose total starts again from nothing counts all of it for the turn.
    turn(&store, lead, 100, 4_000).await;
    // A result without a count, such as an interrupt's answer, keeps the session's total.
    turn(&store, lead, 0, 4_500).await;
    turn(&store, lead, 130, 4_600).await;
    // A new session counts from nothing.
    store
        .write(async |tx| agents::refresh_session(tx, lead, "s-2", at(4_700)).await)
        .await
        .unwrap();
    turn(&store, lead, 80, 5_000).await;
    let turns = sqlx::query_as::<_, (i64, String, Option<i64>, Option<String>, i64, i64, i64, i64, i64, i64)>(
        "SELECT cost_micro_usd, role, area_id, model, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, failed, created_at
         FROM worker_turns WHERE worker_process_id = ? ORDER BY id",
    )
    .bind(lead)
    .fetch_all(store.read())
    .await
    .unwrap();
    let costs: Vec<(i64, i64)> = turns.iter().map(|row| (row.0, row.9)).collect();
    assert_eq!(
        costs,
        [
            (300, 1_000),
            (150, 2_000),
            (0, 3_000),
            (100, 4_000),
            (0, 4_500),
            (30, 4_600),
            (80, 5_000)
        ]
    );
    let first = &turns[0];
    assert_eq!(
        (first.1.as_str(), first.2, first.3.as_deref()),
        ("area_lead", Some(21), Some("sonnet"))
    );
    assert_eq!(
        (first.4, first.5, first.6, first.7, first.8),
        (3, 4, 5, 6, 0)
    );
    assert_eq!(subjects(&store, lead).await, [(None, None); 7]);
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &AgentName::parse("web-lead").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.turns, row.cost_micro_usd), (7, 660));
    let session: i64 =
        sqlx::query_scalar("SELECT session_cost_micro_usd FROM worker_processes WHERE id = ?")
            .bind(lead)
            .fetch_one(store.read())
            .await
            .unwrap();
    assert_eq!(session, 80);
}

#[tokio::test]
async fn a_task_batch_stays_shared_even_with_a_current_or_released_claim() {
    let (_dir, store) = seeded().await;
    let worker = process(&store, 2, Role::TaskWorker, Some(21)).await;
    turn(&store, worker, 10, 1_000).await;
    store
        .write(async |tx| {
            agents::bind_task(tx, worker, TaskId::from_number(1).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    turn(&store, worker, 20, 2_000).await;
    store
        .write(async |tx| {
            agents::bind_task(tx, worker, TaskId::from_number(2).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    // Two bound tasks and no claim name no task.
    turn(&store, worker, 30, 3_000).await;
    exec(
        &store,
        "INSERT INTO claims (id, kind, task_id, worker_id, acquired_at, renewed_at) VALUES (1, 'implementation', 2, 2, 0, 3500)",
    )
    .await
    .unwrap();
    turn(&store, worker, 40, 4_000).await;
    exec(
        &store,
        "UPDATE claims SET released_at = 4500, release_reason = 'released' WHERE id = 1",
    )
    .await
    .unwrap();
    // Neither the last active claim nor the last released one proves a batch split.
    turn(&store, worker, 50, 5_000).await;
    assert_eq!(
        subjects(&store, worker).await,
        [
            (None, None),
            (Some(1), None),
            (None, None),
            (None, None),
            (None, None)
        ]
    );
    let history = store
        .write(async |tx| tasks::history(tx.conn(), TaskId::from_number(1).unwrap()).await)
        .await
        .unwrap();
    assert!(history.turn && history.any(), "{history:?}");
    let untouched = store
        .write(async |tx| tasks::history(tx.conn(), TaskId::from_number(3).unwrap()).await)
        .await
        .unwrap();
    assert!(
        !untouched.turn,
        "a proposal of T-3 is history, but no turn counts for it"
    );
}

#[tokio::test]
async fn deleting_a_batch_member_only_changes_ownership_of_future_turns() {
    let (_dir, store) = seeded().await;
    let worker = process(&store, 2, Role::TaskWorker, Some(21)).await;
    let deleted = TaskId::from_number(1).unwrap();
    let remaining = TaskId::from_number(2).unwrap();
    store
        .write(async |tx| {
            agents::bind_task(tx, worker, deleted).await?;
            agents::bind_task(tx, worker, remaining).await?;
            agents::mark_worker_working(tx, worker).await?;
            tasks::delete(tx, deleted).await
        })
        .await
        .unwrap();
    turn(&store, worker, 80, 20).await;
    turn(&store, worker, 100, 30).await;
    assert_eq!(
        subjects(&store, worker).await,
        [(None, None), (Some(2), None)]
    );
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups[0].coverage.phase, TurnPhase::Shared);
    assert_eq!(groups[0].coverage.owner, None);
    let task = agents::cost_groups(store.read(), None, Some(remaining), None)
        .await
        .unwrap();
    assert_eq!(fold_core::cost::task_report(&task).build_micro_usd, 20);
}

#[tokio::test]
async fn a_review_batch_does_not_charge_the_last_claimed_proposal() {
    let (_dir, store) = seeded().await;
    let reviewer = process(&store, 3, Role::Reviewer, None).await;
    store
        .write(async |tx| {
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(4).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    turn(&store, reviewer, 10, 1_000).await;
    store
        .write(async |tx| {
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(5).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    exec(
        &store,
        "INSERT INTO claims (kind, proposal_id, worker_id, acquired_at, renewed_at) VALUES ('review', 2, 3, 0, 0)",
    )
    .await
    .unwrap();
    turn(&store, reviewer, 25, 2_000).await;
    assert_eq!(
        subjects(&store, reviewer).await,
        [(None, Some(4)), (None, None)]
    );
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups[1].coverage.phase, TurnPhase::Shared);
    assert_eq!(groups[1].cost_micro_usd, 15);
    assert!(groups[1].subject.is_none());
}

#[tokio::test]
async fn the_approved_owner_and_revision_at_turn_start_survive_corrections_and_new_drafts() {
    let (_dir, store) = seeded().await;
    let author = process(&store, 4, Role::TaskWorker, Some(21)).await;
    let reviewer = process(&store, 3, Role::Reviewer, None).await;
    let task = TaskId::from_number(2).unwrap();
    let proposal = ProposalId::from_number(4).unwrap();
    store
        .write(async |tx| {
            sqlx::raw_sql(
                r#"INSERT INTO goals(id,number,owner,created_at) VALUES(5,7,'human:ana',0);
                   INSERT INTO milestones(number,goal_id,key,created_at) VALUES(8,5,'first',0);
                   INSERT INTO goal_criteria(goal_id,version,key,position,required,proof,expect,target)
                     VALUES(5,1,'C1',1,1,'human','works','');
                   INSERT INTO milestone_versions VALUES(5,1,'first',1,'works');
                   INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
                     VALUES(5,1,'works','','human:ana',0,'v1');
                   INSERT INTO goal_submissions VALUES(5,1,'main',0);
                   INSERT INTO goal_decisions VALUES(5,1,'approve','human:ana',0,NULL);
                   INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                               goal_id,goal_version,milestone_key,expected_plan_revision)
                     VALUES('one',1,'s','main',0,'[{"key":"two"}]',0,'publish',5,1,'first',0);
                   INSERT INTO plan_candidate_tasks VALUES('one',1,1,'two',2);
                   INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
                     VALUES('one',1,'approve_and_publish','human:ana',0,8,0);
                   INSERT INTO revisions(id,number,hash,tree_hash,created_at) VALUES(1,1,'h','t',0);
                   INSERT INTO workspaces(id,number,task_id,worker_id,kind,path,base_revision_id,state,created_at)
                     VALUES(1,1,2,4,'task','ws/t-2',1,'active',0);
                   INSERT INTO changesets(id,number,workspace_id,task_id,base_revision_id,tree_hash,message,created_by,created_at)
                     VALUES(1,1,1,2,1,'t2','m','author',0);
                   INSERT INTO proposal_versions(id,proposal_id,version,base_revision_id,tree_hash,head_changeset_id,created_by,created_at)
                     VALUES(9,1,1,1,'t2',1,'author',0);"#,
            )
            .execute(tx.conn())
            .await?;
            agents::bind_task(tx, author, task).await?;
            agents::bind_proposal(tx, reviewer, proposal).await?;
            agents::mark_worker_working(tx, author).await?;
            agents::mark_worker_working(tx, reviewer).await
        })
        .await
        .unwrap();
    exec(
        &store,
        "INSERT INTO reviews(version_id,reviewer_worker_id,verdict,body,created_at)
         VALUES(9,3,'request_changes','revise',15)",
    )
    .await
    .unwrap();
    turn(&store, author, 90, 20).await;
    turn(&store, reviewer, 20, 21).await;
    store
        .write(async |tx| agents::mark_worker_working(tx, author).await)
        .await
        .unwrap();
    exec(
        &store,
        "INSERT INTO proposal_versions(id,proposal_id,version,base_revision_id,tree_hash,head_changeset_id,created_by,created_at)
         VALUES(10,1,2,1,'t2',1,'author',25)",
    )
    .await
    .unwrap();
    turn(&store, author, 120, 30).await;
    exec(
        &store,
        "INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
         VALUES(5,2,'new scope','','human:ana',31,'v2')",
    )
    .await
    .unwrap();

    let groups = agents::cost_groups(store.read(), None, Some(task), None)
        .await
        .unwrap();
    let owner = Some((
        GoalId::from_number(7).unwrap(),
        1,
        MilestoneId::from_number(8).unwrap(),
    ));
    assert!(groups.iter().all(|g| g.coverage.owner == owner));
    assert_eq!(
        groups
            .iter()
            .map(|g| (g.coverage.phase, g.coverage.revision, g.cost_micro_usd))
            .collect::<Vec<_>>(),
        [
            (TurnPhase::Build, None, 90),
            (TurnPhase::Rework, Some((proposal, 1)), 30),
            (TurnPhase::Review, Some((proposal, 1)), 20),
        ]
    );
    let report = fold_core::cost::task_report(&groups);
    assert_eq!((report.build_micro_usd, report.review_micro_usd), (120, 20));

    // The cause is read when the turn starts: version 2 has no verdict yet, so only the failed checks remain; a new request for changes makes it both.
    exec(
        &store,
        "UPDATE proposals SET checks_failed = 1 WHERE id = 1",
    )
    .await
    .unwrap();
    store
        .write(async |tx| agents::mark_worker_working(tx, author).await)
        .await
        .unwrap();
    turn(&store, author, 130, 40).await;
    exec(
        &store,
        "INSERT INTO reviews(version_id,reviewer_worker_id,verdict,body,created_at)
         VALUES(10,3,'request_changes','again',41)",
    )
    .await
    .unwrap();
    store
        .write(async |tx| agents::mark_worker_working(tx, author).await)
        .await
        .unwrap();
    exec(
        &store,
        "UPDATE proposals SET checks_failed = 0 WHERE id = 1",
    )
    .await
    .unwrap();
    turn(&store, author, 140, 50).await;
    store
        .write(async |tx| agents::mark_worker_working(tx, reviewer).await)
        .await
        .unwrap();
    turn(&store, reviewer, 30, 51).await;
    let causes = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT phase, rework_cause FROM worker_turns ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    let cause = |phase: &str, cause: Option<&str>| (phase.to_owned(), cause.map(str::to_owned));
    assert_eq!(
        causes,
        [
            cause("build", None),
            cause("review", None),
            cause("rework", Some("changes")),
            cause("rework", Some("checks")),
            cause("rework", Some("both")),
            cause("review", None),
        ]
    );
    let cleared = sqlx::query_scalar::<_, Option<String>>(
        "SELECT turn_rework_cause FROM worker_processes WHERE id = ?",
    )
    .bind(author)
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(cleared, None, "an idle worker holds no cause");
    let refused = exec(
        &store,
        &format!(
            "INSERT INTO worker_turns(worker_process_id,role,area_id,cost_micro_usd,input_tokens,output_tokens,
                 cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,rework_cause)
             VALUES({author},'task_worker',21,0,0,0,0,0,0,0,60,'shared','checks')"
        ),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:?}").contains("worker_turns_rework_cause"),
        "only a rework turn has a cause: {refused:?}"
    );

    // A turn recorded before owners were, on the goal's task and on a task of no goal.
    for (task, cost, at) in [(2, 7, 61), (1, 11, 62)] {
        exec(
            &store,
            &format!(
                "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                     cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase)
                 VALUES({author},'task_worker',21,{task},{cost},0,0,0,0,0,0,{at},'unknown')"
            ),
        )
        .await
        .unwrap();
    }
    let goal = GoalId::from_number(7).unwrap();
    let groups = agents::cost_groups(store.read(), None, None, Some(goal))
        .await
        .unwrap();
    assert_eq!(
        groups.iter().map(|g| g.cost_micro_usd).sum::<u64>(),
        177,
        "the goal's own turns and its task's turn without an owner, never T-1's"
    );
    assert!(
        groups
            .iter()
            .all(|g| g.coverage.subject_goal == Some(goal) && g.in_goal(goal)),
        "every turn here is on T-2, a task of the goal"
    );
    let all = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(
        all.iter()
            .filter(|g| g.in_goal(goal))
            .map(|g| g.cost_micro_usd)
            .sum::<u64>(),
        177,
        "the project's groups place the same turns in the goal"
    );
    let report = fold_core::cost::goal_report(goal, &groups);
    assert_eq!(report.total.cost_micro_usd, 177);
    assert_eq!(report.owned_total.cost_micro_usd, 170);
    assert_eq!(report.unattributed_total.cost_micro_usd, 7);
    assert_eq!(report.unattributed[0].0, task);
    let rework = report.rework;
    assert_eq!(
        [
            rework.rework.changes.cost_micro_usd,
            rework.rework.checks.cost_micro_usd,
            rework.rework.both.cost_micro_usd,
            rework.rework.unknown.cost_micro_usd,
        ],
        [30, 10, 10, 0]
    );
    assert_eq!(
        (
            rework.review.initial.cost_micro_usd,
            rework.review.revision.cost_micro_usd
        ),
        (20, 10)
    );
    assert!(
        agents::cost_groups(store.read(), None, None, GoalId::from_number(8))
            .await
            .unwrap()
            .is_empty()
    );
}

/// T-3 is split off T-2, the task of G-7's milestone MS-8. Its build and review turns store T-2's receipt when they are recorded, so removing the link and the parent's checklist leaves them in the goal. A turn of T-2 keeps its own receipt and inherits none.
#[tokio::test]
async fn a_split_childs_turns_keep_the_parent_receipt_they_were_recorded_with() {
    let (_dir, store) = seeded().await;
    let author = process(&store, 4, Role::TaskWorker, Some(21)).await;
    let reviewer = process(&store, 3, Role::Reviewer, None).await;
    let parent = process(&store, 2, Role::TaskWorker, Some(21)).await;
    let child = TaskId::from_number(3).unwrap();
    store
        .write(async |tx| {
            sqlx::raw_sql(
                r#"INSERT INTO goals(id,number,owner,created_at) VALUES(5,7,'human:ana',0);
                   INSERT INTO milestones(number,goal_id,key,created_at) VALUES(8,5,'first',0);
                   INSERT INTO goal_criteria(goal_id,version,key,position,required,proof,expect,target)
                     VALUES(5,1,'C1',1,1,'human','works','');
                   INSERT INTO milestone_versions VALUES(5,1,'first',1,'works');
                   INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
                     VALUES(5,1,'works','','human:ana',0,'v1');
                   INSERT INTO goal_submissions VALUES(5,1,'main',0);
                   INSERT INTO goal_decisions VALUES(5,1,'approve','human:ana',0,NULL);
                   INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                               goal_id,goal_version,milestone_key,expected_plan_revision)
                     VALUES('one',1,'s','main',0,'[{"key":"two"}]',0,'publish',5,1,'first',0);
                   INSERT INTO plan_candidate_tasks VALUES('one',1,1,'two',2);
                   INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
                     VALUES('one',1,'approve_and_publish','human:ana',0,8,0);
                   INSERT INTO checklists (id,task_id,name,position,created_at) VALUES (1,2,'Subtasks',1,0);
                   INSERT INTO checklist_items (number,checklist_id,linked_task_id,position,created_at) VALUES (1,1,3,1,0);"#,
            )
            .execute(tx.conn())
            .await?;
            agents::bind_task(tx, author, child).await?;
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(5).unwrap()).await?;
            agents::bind_task(tx, parent, TaskId::from_number(2).unwrap()).await
        })
        .await
        .unwrap();
    turn(&store, author, 40, 20).await;
    turn(&store, reviewer, 15, 21).await;
    turn(&store, parent, 7, 22).await;
    let owners = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        "SELECT owner_task_number, owner_via_task_number FROM worker_turns ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(owners, [(None, Some(2)), (None, Some(2)), (Some(2), None)]);

    let goal = GoalId::from_number(7).unwrap();
    let owner = Some((goal, 1, MilestoneId::from_number(8).unwrap()));
    let in_goal = async || {
        agents::cost_groups(store.read(), None, None, Some(goal))
            .await
            .unwrap()
            .iter()
            .map(|g| (g.coverage.phase, g.coverage.owner, g.cost_micro_usd))
            .collect::<Vec<_>>()
    };
    let expected = [
        (TurnPhase::Build, owner, 40),
        (TurnPhase::Review, owner, 15),
        (TurnPhase::Build, owner, 7),
    ];
    assert_eq!(in_goal().await, expected);
    exec(&store, "DELETE FROM checklist_items WHERE number = 1")
        .await
        .unwrap();
    assert_eq!(
        in_goal().await,
        expected,
        "the link's removal moves no turn"
    );
    exec(&store, "DELETE FROM checklists WHERE id = 1")
        .await
        .unwrap();
    assert_eq!(
        in_goal().await,
        expected,
        "nor the removal of the parent's checklist"
    );

    for (task, owner, via, refusal) in [
        (3, "NULL", 3, "worker_turns owner"),
        (2, "NULL", 2, "worker_turns owner"),
        (3, "3", 2, "worker_turns owner"),
    ] {
        let refused = exec(
            &store,
            &format!(
                "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                     cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,owner_task_number,owner_via_task_number)
                 VALUES({author},'task_worker',21,{task},0,0,0,0,0,0,0,30,'build',{owner},{via})"
            ),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{refused:?}").contains(refusal),
            "{task} {via}: {refused:?}"
        );
    }
}

/// The goal with row id `goal` and number `goal_number`, approved, and the approved and published plan `name` of its milestone `milestone`, which gives each task of `tasks` its receipt.
#[cfg(test)]
fn published_goal(
    goal: i64,
    goal_number: i64,
    milestone: i64,
    name: &str,
    tasks: &[i64],
) -> String {
    let command = tasks
        .iter()
        .map(|task| format!(r#"{{"key":"t{task}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let receipts: String = tasks
        .iter()
        .enumerate()
        .map(|(position, task)| {
            format!(
                "INSERT INTO plan_candidate_tasks VALUES('{name}',1,{},'t{task}',{task});",
                position + 1
            )
        })
        .collect();
    format!(
        r#"INSERT INTO goals(id,number,owner,created_at) VALUES({goal},{goal_number},'human:ana',0);
           INSERT INTO milestones(number,goal_id,key,created_at) VALUES({milestone},{goal},'first',0);
           INSERT INTO goal_criteria(goal_id,version,key,position,required,proof,expect,target)
             VALUES({goal},1,'C1',1,1,'human','works','');
           INSERT INTO milestone_versions VALUES({goal},1,'first',1,'works');
           INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
             VALUES({goal},1,'works','','human:ana',0,'{name}-goal');
           INSERT INTO goal_submissions VALUES({goal},1,'main',0);
           INSERT INTO goal_decisions VALUES({goal},1,'approve','human:ana',0,NULL);
           INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                       goal_id,goal_version,milestone_key,expected_plan_revision)
             VALUES('{name}',1,'s','main',0,'[{command}]',0,'{name}-plan',{goal},1,'first',0);
           {receipts}
           INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
             VALUES('{name}',1,'approve_and_publish','human:ana',0,{milestone},0);"#
    )
}

/// The approved adoption `name` that brings each task of `tasks` into milestone `milestone` of the goal with row id `goal`, the milestone's plan revision `revision`.
#[cfg(test)]
fn adopted(goal: i64, milestone: i64, revision: i64, name: &str, tasks: &[i64]) -> String {
    let (operations, adoptions): (String, String) = tasks
        .iter()
        .enumerate()
        .map(|(position, task)| {
            let position = position + 1;
            (
                format!("INSERT INTO plan_operations(name,version,position,op,task_number) VALUES('{name}',1,{position},'adopt',{task});"),
                format!("INSERT INTO milestone_adoptions VALUES('{name}',1,{position},{task});"),
            )
        })
        .unzip();
    format!(
        r#"{operations}
           INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                       goal_id,goal_version,milestone_key,expected_plan_revision,kind,reason)
             VALUES('{name}',1,'s','human:ana',0,'[]',0,'{name}-adopt',{goal},1,'first',{revision},'adoption','fits');
           {adoptions}
           INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
             VALUES('{name}',1,'approve_and_publish','human:ana',0,{milestone},{revision});"#
    )
}

/// The approved and published stand-alone plan `name`, which gives each task of `tasks` its receipt.
#[cfg(test)]
fn standalone(name: &str, tasks: &[i64]) -> String {
    let command = tasks
        .iter()
        .map(|task| format!(r#"{{"key":"t{task}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let receipts: String = tasks
        .iter()
        .enumerate()
        .map(|(position, task)| {
            format!(
                "INSERT INTO plan_candidate_tasks VALUES('{name}',1,{},'t{task}',{task});",
                position + 1
            )
        })
        .collect();
    format!(
        r#"INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key)
             VALUES('{name}',1,'s','main',0,'[{command}]',0,'{name}-plan');
           {receipts}
           INSERT INTO plan_decisions(name,version,action,actor,created_at)
             VALUES('{name}',1,'approve_and_publish','human:ana',0);"#
    )
}

/// Parent links from each `(parent, child)` pair, one checklist for each parent.
#[cfg(test)]
fn parent_links(links: &[(i64, i64)]) -> String {
    links
        .iter()
        .enumerate()
        .map(|(item, (parent, child))| {
            format!(
                "INSERT OR IGNORE INTO checklists (id,task_id,name,position,created_at) VALUES ({parent},{parent},'Subtasks',1,0);
                 INSERT INTO checklist_items (number,checklist_id,linked_task_id,position,created_at) VALUES ({n},{parent},{child},{n},0);",
                n = item + 1
            )
        })
        .collect()
}

/// G-7 publishes T-2 and G-9 publishes T-5 and T-164 and adopts T-12, a task split off T-2. A stand-alone plan publishes T-14, also split off T-2. Each build turn stores the adoption or milestone receipt of its subject, else of the nearest owned task above it: fewest links first, then the lowest number, through link cycles, and at most 64 links up. A stand-alone receipt owns nothing and does not stop the walk. Review turns inherit through the reviewed proposal's task; batch and lead turns are shared and inherit nothing. Every turn counts in one goal at most, and the trigger refuses any other stored owner.
#[tokio::test]
async fn inherited_owners_are_the_nearest_owned_task_and_count_in_one_goal() {
    let (_dir, store) = seeded().await;
    let tasks: String = (5..=15)
        .chain(99..=164)
        .map(|n| {
            format!("INSERT INTO tasks (id,number,title,created_by,created_at,updated_at) VALUES ({n},{n},'t','fold',0,0);")
        })
        .collect();
    let agents: String = (10..=24)
        .map(|n| format!("INSERT INTO agents (id,name,created_at) VALUES ({n},'agent-{n}',0);"))
        .collect();
    let mut links = vec![
        (2, 3),
        (2, 6),
        (5, 6),
        (3, 7),
        (5, 7),
        (8, 9),
        (9, 8),
        (10, 11),
        (11, 10),
        (5, 11),
        (2, 12),
        (12, 13),
        (2, 14),
        (14, 15),
    ];
    links.extend((99..164).map(|child| (child + 1, child)));
    let seed = format!(
        "{tasks}{agents}{}{}{}{}{}",
        published_goal(5, 7, 8, "seven", &[2]),
        published_goal(6, 9, 10, "nine", &[5, 164]),
        adopted(6, 10, 1, "take", &[12]),
        standalone("loose", &[14]),
        parent_links(&links)
    );
    exec(&store, &seed).await.unwrap();

    // (agent, role, subject, cost): a subject task, a proposal number for a review, or none for a lead.
    let builds = [
        (10, 3, 1),
        (11, 6, 2),
        (12, 7, 4),
        (13, 8, 8),
        (14, 10, 16),
        (15, 100, 32),
        (16, 99, 64),
        (17, 2, 1024),
        (21, 12, 2048),
        (22, 13, 4096),
        (23, 14, 8192),
        (24, 15, 16384),
    ];
    let mut owners = Vec::new();
    for (agent, task, cost) in builds {
        let id = process(&store, agent, Role::TaskWorker, Some(21)).await;
        store
            .write(async |tx| agents::bind_task(tx, id, TaskId::from_number(task).unwrap()).await)
            .await
            .unwrap();
        turn(&store, id, cost, 20).await;
        owners.push(id);
    }
    let reviewer = process(&store, 18, Role::Reviewer, None).await;
    let batch = process(&store, 19, Role::Reviewer, None).await;
    store
        .write(async |tx| {
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(5).unwrap()).await?;
            agents::bind_proposal(tx, batch, ProposalId::from_number(4).unwrap()).await?;
            agents::bind_proposal(tx, batch, ProposalId::from_number(5).unwrap()).await
        })
        .await
        .unwrap();
    turn(&store, reviewer, 128, 21).await;
    turn(&store, batch, 256, 21).await;
    let lead = process(&store, 20, Role::AreaLead, Some(21)).await;
    turn(&store, lead, 512, 22).await;

    type Owned = (
        i64,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let stored: Vec<_> = sqlx::query_as::<_, Owned>(
        "SELECT cost_micro_usd, phase, owner_task_number, owner_via_task_number, owner_adoption_task_number,
                owner_via_adoption_task_number
         FROM worker_turns ORDER BY cost_micro_usd",
    )
    .fetch_all(store.read())
    .await
    .unwrap()
    .into_iter()
    .map(|(cost, phase, owner, via, adoption, via_adoption)| {
        (cost, phase, [owner, via, adoption, via_adoption])
    })
    .collect();
    let build = |cost: i64, via: Option<i64>| (cost, "build".to_owned(), [None, via, None, None]);
    assert_eq!(
        stored,
        [
            build(1, Some(2)),
            build(2, Some(2)),
            build(4, Some(5)),
            build(8, None),
            build(16, Some(5)),
            build(32, Some(164)),
            build(64, None),
            (128, "review".to_owned(), [None, Some(2), None, None]),
            (256, "shared".to_owned(), [None; 4]),
            (512, "shared".to_owned(), [None; 4]),
            (1024, "build".to_owned(), [Some(2), None, None, None]),
            (2048, "build".to_owned(), [None, None, Some(12), None]),
            (4096, "build".to_owned(), [None, None, None, Some(12)]),
            build(8192, Some(2)),
            build(16384, Some(2)),
        ]
    );

    let total = async |goal: Option<GoalId>| {
        agents::cost_groups(store.read(), None, None, goal)
            .await
            .unwrap()
            .iter()
            .map(|group| group.cost_micro_usd)
            .sum::<u64>()
    };
    let seven = total(Some(GoalId::from_number(7).unwrap())).await;
    let nine = total(Some(GoalId::from_number(9).unwrap())).await;
    assert_eq!(
        (seven, nine),
        (1 + 2 + 128 + 1024 + 8192 + 16384, 4 + 16 + 32 + 2048 + 4096)
    );
    assert_eq!(seven & nine, 0, "no turn counts in both goals");
    assert_eq!(total(None).await, 32767);

    let author = owners[2];
    for (task, via, refusal) in [
        (7, "2", "worker_turns owner"),
        (7, "NULL", "worker_turns owner"),
        (99, "164", "worker_turns owner"),
        (3, "5", "worker_turns owner"),
    ] {
        if via != "NULL" {
            let unphased = exec(
                &store,
                &format!(
                    "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                         cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,owner_via_task_number)
                     VALUES({author},'task_worker',21,{task},0,0,0,0,0,0,0,30,{via})"
                ),
            )
            .await
            .unwrap_err();
            assert!(
                format!("{unphased:?}").contains("worker_turns_owner_via"),
                "a turn without a phase stores no inherited owner: {unphased:?}"
            );
        }
        let refused = exec(
            &store,
            &format!(
                "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                     cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,owner_via_task_number)
                 VALUES({author},'task_worker',21,{task},0,0,0,0,0,0,0,30,'build',{via})"
            ),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{refused:?}").contains(refusal),
            "{task} {via}: {refused:?}"
        );
    }
    // (task, phase, owner, via, adoption, via adoption): each names a wrong owner, or a right one beside a second.
    for (task, phase, columns) in [
        (12, "'build'", "NULL,NULL,NULL,NULL"),
        (12, "'build'", "NULL,NULL,NULL,12"),
        (12, "'build'", "NULL,NULL,12,12"),
        (12, "'build'", "NULL,2,12,NULL"),
        (13, "'build'", "NULL,NULL,12,NULL"),
        (13, "'build'", "NULL,NULL,NULL,NULL"),
        (13, "'build'", "NULL,2,NULL,NULL"),
        (14, "'build'", "14,NULL,NULL,NULL"),
        (14, "'build'", "NULL,NULL,NULL,NULL"),
        (12, "NULL", "NULL,NULL,12,NULL"),
        (13, "'unknown'", "NULL,NULL,NULL,12"),
    ] {
        let refused = exec(
            &store,
            &format!(
                "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                     cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,owner_task_number,
                     owner_via_task_number,owner_adoption_task_number,owner_via_adoption_task_number)
                 VALUES({author},'task_worker',21,{task},0,0,0,0,0,0,0,30,{phase},{columns})"
            ),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{refused:?}").contains("worker_turns owner"),
            "{task} {phase} {columns}: {refused:?}"
        );
    }
    for sql in [
        "UPDATE worker_turns SET owner_via_task_number = 5 WHERE owner_via_task_number = 2",
        "DELETE FROM worker_turns WHERE owner_via_task_number IS NOT NULL",
    ] {
        let error = exec(&store, sql).await.unwrap_err();
        assert!(
            error.to_string().contains("worker_turns is append-only"),
            "{error}"
        );
    }
}

/// The first migration that builds on the turn owner migrations, so no database had it before them.
const BUILDS_ON_OWNERS: i64 = 144;

/// A database that applied every migration but the turn owner ones, 0128 to 0130, such as one that took 0131 first, gets the owner columns and the one owner trigger on its next open, and its turns keep no owner.
#[tokio::test]
async fn the_turn_owner_migrations_apply_after_later_migrations() {
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&options)
        .await
        .unwrap();
    let mut without: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let owners = 128..=130;
    assert!(without.iter().any(|migration| migration.version > 130));
    without.migrations = std::borrow::Cow::Owned(
        without
            .migrations
            .iter()
            .filter(|migration| {
                !owners.contains(&migration.version) && migration.version < BUILDS_ON_OWNERS
            })
            .cloned()
            .collect(),
    );
    without.run(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO agents(id,name,created_at) VALUES(1,'web-worker',0);
         INSERT INTO labels(id,name,color,created_at) VALUES(11,'ui','sage',0);
         INSERT INTO areas(id,name,label_id,created_by,created_at) VALUES(21,'web',11,'main',0);
         INSERT INTO tasks(id,number,title,created_by,created_at,updated_at) VALUES(1,1,'one','fold',0,0);
         INSERT INTO worker_processes(id,agent_id,role,area_id,session_id,state,idle_since,started_by,started_at)
           VALUES(1,1,'task_worker',21,'session','idle',0,'human:ana',0);
         INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                                  cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase)
           VALUES(1,'task_worker',21,1,20,0,0,0,0,0,0,1,'build');",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);

    let store = Store::open_project(&paths).await.unwrap();
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(store.read())
            .await
            .unwrap();
    let known: Vec<i64> = sqlx::migrate!("./migrations/project")
        .iter()
        .map(|migration| migration.version)
        .collect();
    assert!(owners.clone().all(|version| applied.contains(&version)));
    assert_eq!(applied, known);
    type Owners = (Option<i64>, Option<i64>, Option<i64>, Option<i64>);
    let stored: Vec<Owners> = sqlx::query_as(
        "SELECT owner_task_number, owner_via_task_number, owner_adoption_task_number, owner_via_adoption_task_number
         FROM worker_turns",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(stored, [(None, None, None, None)]);
    let triggers: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'worker_turns_%owner%' ORDER BY name",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(triggers, ["worker_turns_owner"]);
}

/// The triggers and views of a database, by name.
#[cfg(test)]
async fn schema_objects(store: &Store) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT type, name, sql FROM sqlite_master WHERE type IN ('trigger', 'view') ORDER BY type, name",
    )
    .fetch_all(store.read())
    .await
    .unwrap()
}

/// A database that has 0129 but not 0128 and 0130, as one on the release before adoptions, keeps the owner of every turn it recorded: a stand-alone receipt stays in `owner_task_number` and owns nothing, so no total moves. Its triggers and views end as those of a new database. A turn recorded after the upgrade on the same task stores no owner, and joins the same group as the earlier ones, since both have none. An adoption afterwards moves none of them.
#[tokio::test]
async fn turns_recorded_before_the_turn_owner_migrations_keep_their_owners_and_totals() {
    let dir = tempfile::TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&options)
        .await
        .unwrap();
    let mut without: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    without.migrations = std::borrow::Cow::Owned(
        without
            .migrations
            .iter()
            .filter(|migration| {
                ![128, 130].contains(&migration.version) && migration.version < BUILDS_ON_OWNERS
            })
            .cloned()
            .collect(),
    );
    without.run(&mut conn).await.unwrap();
    let processes: String = [(1, 14), (2, 2), (3, 3), (4, 15)]
        .iter()
        .map(|(id, task)| {
            format!(
                "INSERT INTO agents(id,name,created_at) VALUES({id},'agent-{id}',0);
                 INSERT INTO worker_processes(id,agent_id,role,area_id,session_id,state,idle_since,started_by,started_at)
                   VALUES({id},{id},'task_worker',21,'session-{id}','idle',0,'human:ana',0);
                 INSERT INTO tasks(id,number,title,created_by,created_at,updated_at) VALUES({task},{task},'t','fold',0,0);"
            )
        })
        .collect();
    // (process, task, phase, owner, via, cost) in the shape the release before adoptions stored.
    let turns: String = [
        (2, 2, "'build'", "2", "NULL", 1),
        (3, 3, "'build'", "NULL", "2", 2),
        (1, 14, "'build'", "14", "NULL", 4),
        (1, 14, "NULL", "14", "NULL", 8),
        (4, 15, "'build'", "NULL", "14", 16),
    ]
    .iter()
    .map(|(process, task, phase, owner, via, cost)| {
        format!(
            "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                 cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,owner_task_number,owner_via_task_number)
             VALUES({process},'task_worker',21,{task},{cost},0,0,0,0,0,0,1,{phase},{owner},{via});"
        )
    })
    .collect();
    // One transaction, as the goal rows' deferred keys need.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "BEGIN;
         INSERT INTO labels(id,name,color,created_at) VALUES(11,'ui','sage',0);
         INSERT INTO areas(id,name,label_id,created_by,created_at) VALUES(21,'web',11,'main',0);
         {processes}{}{}{}{turns}
         COMMIT;",
        published_goal(5, 7, 8, "seven", &[2]),
        standalone("loose", &[14]),
        parent_links(&[(2, 3), (14, 15)]),
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);

    let store = Store::open_project(&paths).await.unwrap();
    let (_fresh_dir, _fresh_paths, fresh) = open().await;
    assert_eq!(schema_objects(&store).await, schema_objects(&fresh).await);

    let goal = GoalId::from_number(7).unwrap();
    let first = Some((goal, 1, MilestoneId::from_number(8).unwrap()));
    let seen = async || {
        let mut seen: Vec<_> = agents::cost_groups(store.read(), None, None, None)
            .await
            .unwrap()
            .into_iter()
            .map(|g| {
                (
                    g.task.unwrap().number(),
                    g.coverage.phase,
                    g.coverage.owner,
                    g.turns,
                    g.cost_micro_usd,
                )
            })
            .collect();
        seen.sort_by_key(|row| (row.0, row.4));
        seen
    };
    let goal_totals = async || {
        let groups = agents::cost_groups(store.read(), None, None, Some(goal))
            .await
            .unwrap();
        let report = fold_core::cost::goal_report(goal, &groups);
        (
            report.owned_total.cost_micro_usd,
            report.unattributed_total.cost_micro_usd,
        )
    };
    assert_eq!(
        seen().await,
        [
            (2, TurnPhase::Build, first, 1, 1),
            (3, TurnPhase::Build, first, 1, 2),
            (14, TurnPhase::Build, None, 1, 4),
            (14, TurnPhase::Unknown, None, 1, 8),
            (15, TurnPhase::Build, None, 1, 16),
        ]
    );
    assert_eq!(goal_totals().await, (3, 0));

    store
        .write(async |tx| agents::bind_task(tx, 1, TaskId::from_number(14).unwrap()).await)
        .await
        .unwrap();
    turn(&store, 1, 32, 20).await;
    assert_eq!(
        sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
            "SELECT owner_task_number, owner_adoption_task_number FROM worker_turns WHERE cost_micro_usd = 32",
        )
        .fetch_all(store.read())
        .await
        .unwrap(),
        [(None, None)]
    );
    assert_eq!(
        seen().await,
        [
            (2, TurnPhase::Build, first, 1, 1),
            (3, TurnPhase::Build, first, 1, 2),
            (14, TurnPhase::Unknown, None, 1, 8),
            (14, TurnPhase::Build, None, 2, 36),
            (15, TurnPhase::Build, None, 1, 16),
        ]
    );

    exec(&store, &adopted(5, 8, 1, "take", &[14]))
        .await
        .unwrap();
    let before: Vec<_> = seen().await;
    assert_eq!(before.iter().filter(|row| row.2.is_some()).count(), 2);
    assert_eq!(goal_totals().await, (3, 4 + 8 + 32));
}

/// A stand-alone plan's receipt owns no turn. Once a milestone adopts the task, its next turns name the adoption alone and belong to the milestone; the earlier ones keep no owner and count in the goal as unattributed.
#[tokio::test]
async fn turns_after_an_adoption_belong_to_its_milestone_and_earlier_ones_keep_no_owner() {
    let (_dir, store) = seeded().await;
    let author = process(&store, 4, Role::TaskWorker, Some(21)).await;
    let task = TaskId::from_number(2).unwrap();
    store
        .write(async |tx| {
            sqlx::raw_sql(
                r#"INSERT INTO goals(id,number,owner,created_at) VALUES(5,7,'human:ana',0);
                   INSERT INTO milestones(number,goal_id,key,created_at) VALUES(8,5,'first',0);
                   INSERT INTO goal_criteria(goal_id,version,key,position,required,proof,expect,target)
                     VALUES(5,1,'C1',1,1,'human','works','');
                   INSERT INTO milestone_versions VALUES(5,1,'first',1,'works');
                   INSERT INTO goal_versions(goal_id,version,outcome,rationale,created_by,created_at,request_key)
                     VALUES(5,1,'works','','human:ana',0,'v1');
                   INSERT INTO goal_submissions VALUES(5,1,'main',0);
                   INSERT INTO goal_decisions VALUES(5,1,'approve','human:ana',0,NULL);
                   INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key)
                     VALUES('loose',1,'s','main',0,'[{"key":"two"}]',0,'loose');
                   INSERT INTO plan_candidate_tasks VALUES('loose',1,1,'two',2);
                   INSERT INTO plan_decisions(name,version,action,actor,created_at)
                     VALUES('loose',1,'approve_and_publish','human:ana',0);"#,
            )
            .execute(tx.conn())
            .await?;
            agents::bind_task(tx, author, task).await
        })
        .await
        .unwrap();
    turn(&store, author, 40, 20).await;
    store
        .write(async |tx| {
            sqlx::raw_sql(
                r#"INSERT INTO plan_operations(name,version,position,op,task_number) VALUES('take',1,1,'adopt',2);
                   INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key,
                                               goal_id,goal_version,milestone_key,expected_plan_revision,kind,reason)
                     VALUES('take',1,'s','human:ana',25,'[]',0,'take',5,1,'first',0,'adoption','fits');
                   INSERT INTO milestone_adoptions VALUES('take',1,1,2);
                   INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision)
                     VALUES('take',1,'approve_and_publish','human:ana',25,8,0);"#,
            )
            .execute(tx.conn())
            .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    turn(&store, author, 100, 30).await;

    let owners = sqlx::query_as::<_, (Option<i64>, Option<i64>, i64)>(
        "SELECT owner_task_number, owner_adoption_task_number, cost_micro_usd FROM worker_turns ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(owners, [(None, None, 40), (None, Some(2), 60)]);
    let goal = GoalId::from_number(7).unwrap();
    let groups = agents::cost_groups(store.read(), None, None, Some(goal))
        .await
        .unwrap();
    let mut seen: Vec<_> = groups
        .iter()
        .map(|g| (g.coverage.owner, g.coverage.subject_goal, g.cost_micro_usd))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            (None, Some(goal), 40),
            (
                Some((goal, 1, MilestoneId::from_number(8).unwrap())),
                Some(goal),
                60
            ),
        ]
    );
    let report = fold_core::cost::goal_report(goal, &groups);
    assert_eq!(report.owned_total.cost_micro_usd, 60);
    assert_eq!(report.unattributed_total.cost_micro_usd, 40);

    let refused = exec(
        &store,
        &format!(
            "INSERT INTO worker_turns(worker_process_id,role,area_id,task_id,cost_micro_usd,input_tokens,output_tokens,
                 cache_read_tokens,cache_write_tokens,failed,interrupted,created_at,phase,owner_adoption_task_number)
             VALUES({author},'task_worker',21,1,0,0,0,0,0,0,0,40,'build',2)"
        ),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:?}").contains("worker_turns owner"),
        "a turn names only its own task's adoption: {refused:?}"
    );
}

/// G-7 publishes T-2 and G-9 publishes T-6. T-3 is split off T-2 and T-7 off T-1. Then G-9 adopts T-3 and G-7 adopts T-1. A turn of an adopted task belongs to the adoption, even under a planned parent; a turn of a task split off an adopted one belongs to the parent's adoption. Turns recorded before the adoptions keep the owner they had, so T-3's first turn stays in G-7 and is not listed in G-9, and T-1's first turn stays without an owner and is listed in G-7 as unattributed. Removing the links moves nothing.
#[tokio::test]
async fn adoptions_own_the_turns_recorded_after_them_and_move_none_before() {
    let (_dir, store) = seeded().await;
    let agents: String = (10..=16)
        .map(|n| format!("INSERT INTO agents (id,name,created_at) VALUES ({n},'agent-{n}',0);"))
        .collect();
    let seed = format!(
        "INSERT INTO tasks (id,number,title,created_by,created_at,updated_at) VALUES (6,6,'t','fold',0,0),(7,7,'t','fold',0,0);
         {agents}{}{}{}",
        published_goal(5, 7, 8, "seven", &[2]),
        published_goal(6, 9, 10, "nine", &[6]),
        parent_links(&[(2, 3), (1, 7)])
    );
    exec(&store, &seed).await.unwrap();
    let build = async |agent: i64, task: u32, cost: u64| {
        let id = process(&store, agent, Role::TaskWorker, Some(21)).await;
        store
            .write(async |tx| agents::bind_task(tx, id, TaskId::from_number(task).unwrap()).await)
            .await
            .unwrap();
        turn(&store, id, cost, 20).await;
    };
    build(10, 3, 1).await;
    build(11, 7, 2).await;
    build(16, 1, 64).await;
    exec(
        &store,
        &format!(
            "{}{}",
            adopted(6, 10, 1, "three", &[3]),
            adopted(5, 8, 1, "one", &[1])
        ),
    )
    .await
    .unwrap();
    build(12, 3, 4).await;
    let reviewer = process(&store, 13, Role::Reviewer, None).await;
    store
        .write(async |tx| {
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(5).unwrap()).await
        })
        .await
        .unwrap();
    turn(&store, reviewer, 8, 21).await;
    build(14, 7, 16).await;
    build(15, 1, 32).await;

    type Owned = (i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>);
    let stored: Vec<_> = sqlx::query_as::<_, Owned>(
        "SELECT cost_micro_usd, owner_task_number, owner_via_task_number, owner_adoption_task_number,
                owner_via_adoption_task_number
         FROM worker_turns ORDER BY cost_micro_usd",
    )
    .fetch_all(store.read())
    .await
    .unwrap()
    .into_iter()
    .map(|(cost, owner, via, adoption, via_adoption)| (cost, [owner, via, adoption, via_adoption]))
    .collect();
    assert_eq!(
        stored,
        [
            (1, [None, Some(2), None, None]),
            (2, [None; 4]),
            (4, [None, None, Some(3), None]),
            (8, [None, None, Some(3), None]),
            (16, [None, None, None, Some(1)]),
            (32, [None, None, Some(1), None]),
            (64, [None; 4]),
        ]
    );

    let seven = GoalId::from_number(7).unwrap();
    let nine = GoalId::from_number(9).unwrap();
    let reports = async || {
        let mut totals = Vec::new();
        for goal in [seven, nine] {
            let groups = agents::cost_groups(store.read(), None, None, Some(goal))
                .await
                .unwrap();
            let report = fold_core::cost::goal_report(goal, &groups);
            totals.push((
                report.owned_total.cost_micro_usd,
                report.unattributed_total.cost_micro_usd,
                groups.iter().map(|g| g.cost_micro_usd).sum::<u64>(),
            ));
        }
        totals
    };
    let expected = [(1 + 16 + 32, 64, 1 + 16 + 32 + 64), (4 + 8, 0, 4 + 8)];
    assert_eq!(reports().await, expected);
    assert_eq!(
        (1 + 16 + 32 + 64) & (4 + 8),
        0,
        "no turn counts in both goals"
    );
    exec(&store, "DELETE FROM checklist_items").await.unwrap();
    assert_eq!(
        reports().await,
        expected,
        "removing the links moves no turn"
    );
}

/// One turn as fold recorded it while it gave workers an advisor: its stored advisor and subagent counts, by model where given, and its per-model dollars. New turns store no advisor counts, so only a direct insert makes such a turn.
#[cfg(test)]
struct OldTurn {
    millis: i64,
    cost: i64,
    advisor: Option<(i64, i64)>,
    advisor_models: Vec<(&'static str, i64, i64)>,
    subagent: Option<(i64, i64)>,
    subagent_models: Vec<(&'static str, i64)>,
    models: Vec<(&'static str, i64)>,
}

#[cfg(test)]
async fn insert_old_turn(store: &Store, worker: i64, turn: &OldTurn) {
    let pair = |value: Option<(i64, i64)>| match value {
        Some((calls, input)) => format!("{calls}, {input}, 0, 0, 0"),
        None => "NULL, NULL, NULL, NULL, NULL".to_owned(),
    };
    let sql = format!(
        "INSERT INTO worker_turns (worker_process_id, role, area_id, model, cost_micro_usd, input_tokens,
             output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, cost_reported,
             advisor_calls, advisor_input, advisor_output, advisor_read, advisor_write,
             subagent_calls, subagent_input, subagent_output, subagent_read, subagent_write)
         SELECT id, role, area_id, model, {}, 0, 0, 0, 0, 0, 0, {}, 1, {}, {} FROM worker_processes WHERE id = {worker}",
        turn.cost,
        turn.millis,
        pair(turn.advisor),
        pair(turn.subagent),
    );
    exec(store, &sql).await.unwrap();
    let id = count(store, "SELECT MAX(id) FROM worker_turns").await;
    for (model, calls, input) in &turn.advisor_models {
        exec(
            store,
            &format!(
                "INSERT INTO worker_turn_helper_models (turn_id, kind, model, calls, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
                 VALUES ({id}, 'advisor', '{model}', {calls}, {input}, 0, 0, 0)"
            ),
        )
        .await
        .unwrap();
    }
    for (model, calls) in &turn.subagent_models {
        exec(
            store,
            &format!(
                "INSERT INTO worker_turn_helper_models (turn_id, kind, model, calls) VALUES ({id}, 'subagent', '{model}', {calls})"
            ),
        )
        .await
        .unwrap();
    }
    for (model, cost) in &turn.models {
        exec(
            store,
            &format!(
                "INSERT INTO worker_turn_models (turn_id, model, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
                 VALUES ({id}, '{model}', {cost}, 0, 0, 0, 0)"
            ),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn stored_advisor_dollars_still_come_from_reconciled_model_rows_and_a_known_subagent_count() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let opus = HelperModel {
        model: Some("claude-opus-5-5".to_owned()),
        calls: 1,
        tokens: Some(Tokens {
            input: 10,
            ..Tokens::default()
        }),
    };
    let haiku = HelperModel {
        model: Some("claude-haiku-5-5".to_owned()),
        calls: 2,
        tokens: None,
    };
    let turns = [
        // A subagent still running at the result leaves this turn's subagent unknown.
        OldTurn {
            millis: 20,
            cost: 4,
            advisor: Some((0, 0)),
            advisor_models: Vec::new(),
            subagent: None,
            subagent_models: Vec::new(),
            models: Vec::new(),
        },
        OldTurn {
            millis: 21,
            cost: 104,
            advisor: Some((1, 10)),
            advisor_models: vec![("claude-opus-5-5", 1, 10)],
            subagent: Some((0, 0)),
            subagent_models: Vec::new(),
            models: vec![("sonnet", 4), ("claude-opus-5-5", 100)],
        },
        OldTurn {
            millis: 22,
            cost: 12,
            advisor: Some((0, 0)),
            advisor_models: Vec::new(),
            subagent: None,
            subagent_models: vec![("claude-haiku-5-5", 2)],
            models: vec![("sonnet", 5), ("claude-haiku-5-5", 7)],
        },
    ];
    for turn in &turns {
        insert_old_turn(&store, lead, turn).await;
    }
    let measured = HelperStatus::Measured(HelperReports {
        reports: 2,
        calls: 2,
        tokens: None,
    });
    let known = agents::cost_groups(store.read(), Some(at(21)), None, None)
        .await
        .unwrap();
    let group = &known[0];
    assert_eq!(group.cost_micro_usd, 116);
    assert_eq!(
        group.coverage.subagent, measured,
        "a turn with no subagent counts as a report; requests seen without tokens leave the tokens unknown"
    );
    assert_eq!(group.helpers.advisor.models, Some(vec![opus.clone()]));
    assert_eq!(group.helpers.advisor.cost_micro_usd, Some(100));
    assert_eq!(group.helpers.subagent.models, Some(vec![haiku.clone()]));
    assert_eq!(group.helpers.subagent.cost_micro_usd, Some(7));
    let all = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    let group = &all[0];
    assert_eq!(
        group.cost_micro_usd, 120,
        "the advisor's dollars stay in the total"
    );
    assert_eq!(group.coverage.subagent, measured);
    assert_eq!(group.helpers.advisor.models, Some(vec![opus]));
    assert_eq!(
        group.helpers.advisor.cost_micro_usd,
        Some(100),
        "a turn that consulted no advisor owes it nothing, whatever its subagents did"
    );
    assert_eq!(
        group.helpers.subagent.cost_micro_usd, None,
        "the first turn's subagent is unknown"
    );
}

#[tokio::test]
async fn a_new_turn_stores_no_advisor_counts() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    store
        .write(async |tx| {
            agents::mark_worker_working(tx, lead).await?;
            let totals = TurnTotals {
                reported_micro_usd: 9,
                cost_reported: true,
                subagent: Some(HelperUsage::default()),
                ..TurnTotals::default()
            };
            agents::record_turn(tx, lead, totals, at(20)).await
        })
        .await
        .unwrap();
    let stored = sqlx::query_as::<_, (Option<i64>, Option<i64>, i64)>(
        "SELECT advisor_calls, subagent_calls,
                (SELECT COUNT(*) FROM worker_turn_helper_models WHERE kind = 'advisor')
         FROM worker_turns WHERE worker_process_id = ?",
    )
    .bind(lead)
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(stored, (None, Some(0), 0));
}

/// The stored per-model rows of every turn of row `id`, oldest first: (model, cost, input, thinking).
#[cfg(test)]
async fn model_rows(store: &Store, id: i64) -> Vec<(i64, String, i64, i64, Option<i64>)> {
    sqlx::query_as::<_, (i64, String, i64, i64, Option<i64>)>(
        "SELECT m.turn_id, m.model, m.cost_micro_usd, m.input_tokens, m.thinking_tokens
         FROM worker_turn_models m JOIN worker_turns x ON x.id = m.turn_id
         WHERE x.worker_process_id = ? ORDER BY m.turn_id, m.model",
    )
    .bind(id)
    .fetch_all(store.read())
    .await
    .unwrap()
}

#[cfg(test)]
fn turn_model(model: &str, cost: u64, input: u64) -> TurnModel {
    TurnModel {
        model: model.to_owned(),
        cost_micro_usd: cost,
        tokens: Tokens {
            input,
            ..Tokens::default()
        },
        thinking_tokens: Some(input / 2),
    }
}

#[tokio::test]
async fn per_model_rows_are_kept_only_when_their_dollars_make_up_the_turn() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let record = async |reported: u64, models: Vec<TurnModel>, millis: i64| {
        store
            .write(async |tx| {
                agents::mark_worker_working(tx, lead).await?;
                let totals = TurnTotals {
                    reported_micro_usd: reported,
                    cost_reported: true,
                    thinking_tokens: Some(7),
                    models: models.clone(),
                    ..TurnTotals::default()
                };
                agents::record_turn(tx, lead, totals, at(millis)).await
            })
            .await
            .unwrap();
    };
    // The probe's advisor turn: $0.00384047 of Haiku and $0.129536 of Opus, $0.13337647 in all.
    record(
        133_376,
        vec![
            turn_model("claude-haiku-5-5", 3_840, 4),
            turn_model("claude-opus-5-5", 129_536, 31_914),
        ],
        20,
    )
    .await;
    // Rows that do not add up to the 1000 the turn added are no split.
    record(134_376, vec![turn_model("claude-haiku-5-5", 900, 2)], 30).await;
    // A runtime without per-model counts.
    record(135_376, Vec::new(), 40).await;
    // A process that counted again from nothing: the whole report is the turn's, and so is its row.
    record(500, vec![turn_model("claude-haiku-5-5", 500, 2)], 50).await;
    let turns = sqlx::query_as::<_, (i64, i64, Option<i64>)>(
        "SELECT id, cost_micro_usd, thinking_tokens FROM worker_turns WHERE worker_process_id = ? ORDER BY id",
    )
    .bind(lead)
    .fetch_all(store.read())
    .await
    .unwrap();
    let costs: Vec<i64> = turns.iter().map(|(_, cost, _)| *cost).collect();
    assert_eq!(costs, [133_376, 1_000, 1_000, 500]);
    assert!(turns.iter().all(|(_, _, thinking)| *thinking == Some(7)));
    let (first, last) = (turns[0].0, turns[3].0);
    assert_eq!(
        model_rows(&store, lead).await,
        [
            (first, "claude-haiku-5-5".to_owned(), 3_840, 4, Some(2)),
            (
                first,
                "claude-opus-5-5".to_owned(),
                129_536,
                31_914,
                Some(15_957)
            ),
            (last, "claude-haiku-5-5".to_owned(), 500, 2, Some(1)),
        ]
    );
    assert!(
        exec(&store, "DELETE FROM worker_turn_models")
            .await
            .is_err(),
        "the rows are append-only"
    );
    assert!(
        exec(&store, "UPDATE worker_turn_models SET cost_micro_usd = 0")
            .await
            .is_err()
    );
    // A name longer than the table takes leaves the split unknown; the turn itself is still kept.
    let before = model_rows(&store, lead).await;
    record(1_000, vec![turn_model(&"m".repeat(129), 500, 2)], 60).await;
    assert_eq!(model_rows(&store, lead).await, before);
    let kept = sqlx::query_scalar::<_, i64>(
        "SELECT cost_micro_usd FROM worker_turns WHERE worker_process_id = ? ORDER BY id DESC LIMIT 1",
    )
    .bind(lead)
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(kept, 500);
}

#[tokio::test]
async fn helper_rows_by_model_add_up_to_the_turns_helper_counts_or_are_left_out() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let opus = |calls: u64, input: u64| HelperModel {
        model: Some("claude-opus-5-5".to_owned()),
        calls,
        tokens: Some(Tokens {
            input,
            ..Tokens::default()
        }),
    };
    let seen = |model: Option<&str>| HelperModel {
        model: model.map(str::to_owned),
        calls: 2,
        tokens: None,
    };
    let usage = |calls: u64, input: u64| HelperUsage {
        calls,
        tokens: Tokens {
            input,
            ..Tokens::default()
        },
    };
    let unnamed = HelperModel {
        model: None,
        ..opus(1, 20)
    };
    let cases = [
        // Rows that add up.
        (Some(usage(2, 30)), vec![opus(1, 10), unnamed.clone()]),
        // Subagent requests seen without tokens.
        (None, vec![seen(Some("claude-haiku-5-5")), seen(None)]),
        // A sum that differs from the turn's subagent counts.
        (Some(usage(2, 31)), vec![opus(1, 10), unnamed]),
        // A model named twice.
        (None, vec![seen(Some("a")), seen(Some("a"))]),
        // Rows without a measured total.
        (None, vec![opus(1, 10)]),
        // A name longer than the table takes.
        (
            Some(usage(1, 10)),
            vec![HelperModel {
                model: Some("m".repeat(129)),
                ..opus(1, 10)
            }],
        ),
    ];
    for (index, (subagent, subagent_models)) in cases.into_iter().enumerate() {
        let millis = 20 + i64::try_from(index).unwrap();
        store
            .write(async |tx| {
                agents::mark_worker_working(tx, lead).await?;
                let totals = TurnTotals {
                    subagent,
                    subagent_models: subagent_models.clone(),
                    ..TurnTotals::default()
                };
                agents::record_turn(tx, lead, totals, at(millis)).await
            })
            .await
            .unwrap();
    }
    let rows = sqlx::query_as::<_, (i64, String, Option<String>, i64, Option<i64>)>(
        "SELECT turn_id, kind, model, calls, input_tokens FROM worker_turn_helper_models
         ORDER BY turn_id, kind, model",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    let first = rows[0].0;
    let row = |turn: i64, model: Option<&str>, calls, input| {
        (
            turn,
            "subagent".to_owned(),
            model.map(str::to_owned),
            calls,
            input,
        )
    };
    assert_eq!(
        rows,
        [
            row(first, None, 1, Some(20)),
            row(first, Some("claude-opus-5-5"), 1, Some(10)),
            row(first + 1, None, 2, None),
            row(first + 1, Some("claude-haiku-5-5"), 2, None),
        ]
    );
    let subagent = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT subagent_calls FROM worker_turns WHERE id = ?",
    )
    .bind(first + 1)
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(subagent, None, "requests without tokens are no measurement");
    assert!(
        exec(&store, "DELETE FROM worker_turn_helper_models")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_launch_that_turned_the_advisor_off_has_no_advisor_to_measure() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let launch = routes::Route {
        runtime: Runtime::Claude,
        account: AccountName::default_account(),
        account_added_at: None,
        native: false,
        native_key: None,
        model: Some("sonnet".to_owned()),
        advisor_disabled: true,
        effort: None,
        experiment_arm: None,
        prompt_fingerprint: None,
        session_id: "s-1".to_owned(),
        started_at: at(10),
        pid: None,
    };
    store
        .write(async |tx| routes::record(tx, lead, &launch).await)
        .await
        .unwrap();
    turn(&store, lead, 10, 20).await;
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups[0].coverage.advisor, HelperStatus::NotApplicable);
    assert_eq!(groups[0].coverage.subagent, HelperStatus::Unavailable);
    let latest = routes::latest(store.read(), lead, "s-1")
        .await
        .unwrap()
        .unwrap();
    assert!(latest.advisor_disabled);
}

#[tokio::test]
async fn a_new_runtime_and_an_unreported_turn_do_not_relabel_the_previous_launch() {
    let (_dir, store) = seeded().await;
    let worker = process(&store, 3, Role::Reviewer, None).await;
    let mut launch = routes::Route {
        runtime: Runtime::Claude,
        account: AccountName::default_account(),
        account_added_at: None,
        native: false,
        native_key: None,
        model: Some("sonnet".to_owned()),
        advisor_disabled: false,
        effort: None,
        experiment_arm: None,
        prompt_fingerprint: None,
        session_id: "s-3".to_owned(),
        started_at: at(10),
        pid: None,
    };
    store
        .write(async |tx| {
            agents::bind_proposal(tx, worker, ProposalId::from_number(4).unwrap()).await?;
            routes::record(tx, worker, &launch).await
        })
        .await
        .unwrap();
    turn(&store, worker, 10, 11).await;
    launch.runtime = Runtime::Omp;
    launch.session_id = "fresh".to_owned();
    launch.started_at = at(12);
    launch.account = AccountName::parse("review").unwrap();
    launch.account_added_at = Some(at(1));
    launch.native = true;
    launch.native_key = Some("a".repeat(32));
    launch.model = Some(ASTRA.to_owned());
    store
        .write(async |tx| {
            agents::refresh_session(tx, worker, &launch.session_id, launch.started_at).await?;
            routes::plan(tx, worker, launch.runtime, Some(ASTRA)).await?;
            routes::record(tx, worker, &launch).await?;
            agents::set_worker_context(tx, worker, Some(ASTRA), None).await?;
            agents::record_turn(tx, worker, TurnTotals::default(), at(13)).await
        })
        .await
        .unwrap();
    // The failed turn added 50 to the native session without a reliable report.
    // On resume the observed 50 is not part of this turn's 15.
    let resumed = TurnTotals {
        baseline_micro_usd: Some(50),
        reported_micro_usd: 65,
        cost_reported: true,
        tokens_reported: true,
        ..TurnTotals::default()
    };
    store
        .write(async |tx| agents::record_turn(tx, worker, resumed, at(14)).await)
        .await
        .unwrap();
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].coverage.runtime, Some(Runtime::Claude));
    assert_eq!(groups[0].cost_micro_usd, 10);
    assert_eq!(groups[1].coverage.runtime, Some(Runtime::Omp));
    assert_eq!(groups[1].cost_micro_usd, 15);
    // Each group names the login its launch ran on, never a later one.
    assert_eq!(
        groups[0].login,
        Some(fold_core::cost::TurnLogin {
            account: AccountName::default_account(),
            added_at: None,
        })
    );
    assert_eq!(
        groups[1].login,
        Some(fold_core::cost::TurnLogin {
            account: AccountName::parse("review").unwrap(),
            added_at: Some(at(1)),
        })
    );
    let totals = agents::cost_totals(store.read(), at(14), at(0))
        .await
        .unwrap();
    assert_eq!((totals.today, totals.all_time), (15, 25));
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &AgentName::parse("reviewer-1").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.cost_micro_usd, 25);
    assert_eq!(groups[1].turns, 2);
    assert_eq!(groups[1].coverage.cost_reports, 1);
    assert_eq!(groups[1].coverage.token_reports, 1);
    // omp runs no advisor and no subagent tool: that is no missing measurement.
    assert_eq!(groups[0].coverage.advisor, HelperStatus::Unavailable);
    assert_eq!(groups[1].coverage.advisor, HelperStatus::NotApplicable);
    assert_eq!(groups[1].coverage.subagent, HelperStatus::NotApplicable);
}

#[tokio::test]
async fn the_cost_groups_slots_and_totals_count_every_worker_in_its_range() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let worker = process(&store, 2, Role::TaskWorker, Some(21)).await;
    let reviewer = process(&store, 3, Role::Reviewer, None).await;
    store
        .write(async |tx| {
            agents::bind_task(tx, worker, TaskId::from_number(2).unwrap()).await?;
            agents::bind_proposal(tx, reviewer, ProposalId::from_number(4).unwrap()).await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    turn(&store, lead, 100, 1_000).await;
    turn(&store, worker, 200, SLOT_MILLIS + 5).await;
    turn(&store, worker, 260, SLOT_MILLIS + 9).await;
    turn(&store, reviewer, 40, 3 * SLOT_MILLIS).await;
    // A stopped worker keeps its turns.
    store
        .write(async |tx| {
            agents::set_worker_state(tx, worker, WorkerState::Stopped, at(4 * SLOT_MILLIS)).await
        })
        .await
        .unwrap();

    let all = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    let summary: Vec<(&str, u64, u64, Option<String>)> = all
        .iter()
        .map(|group| {
            (
                group.agent.as_str(),
                group.turns,
                group.cost_micro_usd,
                group
                    .subject
                    .as_ref()
                    .map(|(task, title)| format!("{task} {title}")),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("web-lead", 1, 100, None),
            ("web-worker", 2, 260, Some("T-2 two".to_owned())),
            ("reviewer-1", 1, 40, Some("T-2 two".to_owned())),
        ]
    );
    assert_eq!(all[1].state, WorkerState::Stopped);
    assert_eq!(
        all[1].tokens,
        fold_core::cost::Tokens {
            input: 6,
            output: 8,
            cache_read: 10,
            cache_write: 12
        },
        "each turn's own usage, summed"
    );
    assert_eq!(all[1].task, TaskId::from_number(2));
    assert_eq!(all[2].proposal, ProposalId::from_number(4));
    assert_eq!(
        (all[1].first_at, all[1].last_at),
        (at(SLOT_MILLIS + 5), at(SLOT_MILLIS + 9))
    );

    let recent = agents::cost_groups(store.read(), Some(at(SLOT_MILLIS)), None, None)
        .await
        .unwrap();
    assert_eq!(recent.len(), 2);
    let of_task = agents::cost_groups(store.read(), None, TaskId::from_number(2), None)
        .await
        .unwrap();
    assert_eq!(of_task.len(), 2, "the build and the review of T-2");
    assert!(
        agents::cost_groups(store.read(), None, TaskId::from_number(1), None)
            .await
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        agents::cost_slots(store.read(), None, SLOT_MILLIS)
            .await
            .unwrap(),
        [
            CostSlot {
                start: at(0),
                role: Role::AreaLead,
                cost_micro_usd: 100,
                tokens: 18
            },
            CostSlot {
                start: at(SLOT_MILLIS),
                role: Role::TaskWorker,
                cost_micro_usd: 260,
                tokens: 36
            },
            CostSlot {
                start: at(3 * SLOT_MILLIS),
                role: Role::Reviewer,
                cost_micro_usd: 40,
                tokens: 18
            },
        ]
    );
    let slot = |role: Role, cost_micro_usd: u64, tokens: u64| CostSlot {
        start: at(0),
        role,
        cost_micro_usd,
        tokens,
    };
    assert_eq!(
        agents::cost_slots(store.read(), None, LONG_SLOT_MILLIS)
            .await
            .unwrap(),
        [
            slot(Role::AreaLead, 100, 18),
            slot(Role::Reviewer, 40, 18),
            slot(Role::TaskWorker, 260, 36),
        ],
        "an hour slot holds the first three quarter hours"
    );
    assert_eq!(
        agents::cost_totals(store.read(), at(SLOT_MILLIS), at(3 * SLOT_MILLIS))
            .await
            .unwrap(),
        CostTotals {
            all_time: 400,
            today: 300,
            week: 40,
            all_time_tokens: 72,
            all_time_reported: true,
            today_reported: true,
            week_reported: true,
        }
    );
}

/// A range whose turns reported no cost has an unknown amount, not $0; a range without turns is a known zero.
#[tokio::test]
async fn project_totals_say_which_ranges_no_turn_reported_a_cost_for() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    assert_eq!(
        agents::cost_totals(store.read(), at(0), at(0))
            .await
            .unwrap(),
        CostTotals::default(),
        "no turn at all is a known zero"
    );
    let unreported = TurnTotals {
        input_tokens: 3,
        tokens_reported: true,
        ..TurnTotals::default()
    };
    store
        .write(async |tx| {
            agents::mark_worker_working(tx, lead).await?;
            agents::record_turn(tx, lead, unreported, at(100)).await
        })
        .await
        .unwrap();
    let totals = agents::cost_totals(store.read(), at(200), at(50))
        .await
        .unwrap();
    assert_eq!(
        (totals.all_time, totals.all_time_reported),
        (0, false),
        "a turn without a report is unknown"
    );
    assert!(totals.today_reported, "today holds no turn");
    assert!(!totals.week_reported);
    turn(&store, lead, 70, 300).await;
    let totals = agents::cost_totals(store.read(), at(200), at(50))
        .await
        .unwrap();
    assert_eq!((totals.all_time, totals.today, totals.week), (70, 70, 70));
    assert!(totals.all_time_reported && totals.today_reported && totals.week_reported);
}

#[tokio::test]
async fn a_turn_is_append_only_and_carries_its_workers_role_and_area() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    turn(&store, lead, 5, 1_000).await;
    let insert = |role: &str, area: &str| {
        format!(
            "INSERT INTO worker_turns (worker_process_id, role, area_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES ({lead}, '{role}', {area}, 0, 0, 0, 0, 0, 0, 0, 0)"
        )
    };
    for (role, area) in [("reviewer", "21"), ("area_lead", "NULL")] {
        let error = exec(&store, &insert(role, area)).await.unwrap_err();
        assert!(
            error.to_string().contains("worker_turns_of_worker"),
            "{error}"
        );
    }
    exec(&store, &insert("area_lead", "21")).await.unwrap();
    let both = exec(
        &store,
        &format!(
            "INSERT INTO worker_turns (worker_process_id, role, area_id, task_id, proposal_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES ({lead}, 'area_lead', 21, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0)"
        ),
    )
    .await
    .unwrap_err();
    assert!(both.to_string().contains("CHECK"), "{both}");
    for sql in [
        "UPDATE worker_turns SET cost_micro_usd = 9",
        "DELETE FROM worker_turns",
    ] {
        let error = exec(&store, sql).await.unwrap_err();
        assert!(
            error.to_string().contains("worker_turns is append-only"),
            "{error}"
        );
    }
    assert_eq!(count(&store, "SELECT COUNT(*) FROM worker_turns").await, 2);
}

/// A turn keeps its first and largest request and its cache writes by lifetime only in a shape that holds: a peak with its first, no smaller than it, and a split that adds up to the turn's cache writes.
#[tokio::test]
async fn a_turn_stores_its_context_and_cache_split_only_in_shapes_that_hold() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let measured = TurnTotals {
        reported_micro_usd: 10,
        cost_reported: true,
        tokens_reported: true,
        cache_write_tokens: 96,
        context: Some(TurnContext {
            first: 30_000,
            peak: 45_000,
        }),
        cache_writes: Some(CacheWrites {
            five_minutes: 0,
            one_hour: 96,
        }),
        ..TurnTotals::default()
    };
    let unsound = TurnTotals {
        reported_micro_usd: 20,
        cost_reported: true,
        tokens_reported: true,
        cache_write_tokens: 50,
        context: Some(TurnContext { first: 9, peak: 8 }),
        cache_writes: Some(CacheWrites {
            five_minutes: 10,
            one_hour: 10,
        }),
        ..TurnTotals::default()
    };
    for (totals, millis) in [(measured, 100), (unsound, 200)] {
        store
            .write(async |tx| {
                agents::mark_worker_working(tx, lead).await?;
                agents::record_turn(tx, lead, totals, at(millis)).await
            })
            .await
            .unwrap();
    }
    let measured = TurnContextFacts {
        role: Role::AreaLead,
        context: Some(TurnContext {
            first: 30_000,
            peak: 45_000,
        }),
        cache_writes: Some(CacheWrites {
            five_minutes: 0,
            one_hour: 96,
        }),
    };
    let unknown = TurnContextFacts {
        role: Role::AreaLead,
        context: None,
        cache_writes: None,
    };
    assert_eq!(
        agents::turn_contexts(store.read(), None).await.unwrap(),
        [measured, unknown]
    );
    assert_eq!(
        agents::turn_contexts(store.read(), Some(at(150)))
            .await
            .unwrap(),
        [unknown]
    );

    let insert = |columns: &str, values: &str| {
        format!(
            "INSERT INTO worker_turns (worker_process_id, role, area_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, {columns}) VALUES ({lead}, 'area_lead', 21, 0, 0, 0, 0, 96, 0, 0, 300, {values})"
        )
    };
    for (columns, values) in [
        ("first_context_tokens", "5"),
        ("peak_context_tokens", "5"),
        ("first_context_tokens, peak_context_tokens", "6, 5"),
        ("first_context_tokens, peak_context_tokens", "-1, 5"),
        ("cache_write_5m_tokens", "96"),
        ("cache_write_1h_tokens", "96"),
        ("cache_write_5m_tokens, cache_write_1h_tokens", "10, 10"),
        ("cache_write_5m_tokens, cache_write_1h_tokens", "-4, 100"),
    ] {
        let error = exec(&store, &insert(columns, values)).await.unwrap_err();
        assert!(
            error.to_string().contains("CHECK"),
            "{columns} {values}: {error}"
        );
    }
    exec(
        &store,
        &insert(
            "first_context_tokens, peak_context_tokens, cache_write_5m_tokens, cache_write_1h_tokens",
            "5, 5, 90, 6",
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_detached_settlement_only_advances_cost_and_is_not_charged_on_resume() {
    let (_dir, store) = seeded().await;
    let id = process(&store, 3, Role::Reviewer, None).await;
    let agent = AgentName::parse("reviewer-1").unwrap();
    store
        .write(async |tx| agents::mark_worker_working(tx, id).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let mut expected = agents::find_worker_process(&mut conn, &agent)
        .await
        .unwrap()
        .unwrap();
    let settlement = TurnTotals {
        baseline_micro_usd: Some(0),
        reported_micro_usd: 40,
        cost_reported: true,
        tokens_reported: true,
        cache_read_tokens: 7,
        cache_write_tokens: 9,
        ..TurnTotals::default()
    };
    store
        .write(async |tx| agents::record_interruption(tx, id, settlement.clone(), at(20)).await)
        .await
        .unwrap();
    expected.cost_micro_usd = 40;
    assert_eq!(
        agents::find_worker_process(&mut conn, &agent)
            .await
            .unwrap(),
        Some(expected)
    );
    let groups = agents::cost_groups(&mut *conn, None, None, None)
        .await
        .unwrap();
    assert_eq!((groups[0].turns, groups[0].coverage.interrupted), (0, 1));
    assert_eq!(groups[0].coverage.cost_reports, 1);
    assert_eq!(groups[0].tokens.total(), 0);
    assert_eq!(groups[0].cost_micro_usd, 40);
    let resumed = TurnTotals {
        reported_micro_usd: 55,
        ..settlement
    };
    store
        .write(async |tx| {
            agents::restart_worker_process(tx, id, at(30)).await?;
            agents::record_turn(tx, id, resumed, at(40)).await
        })
        .await
        .unwrap();
    let totals = agents::cost_totals(&mut *conn, at(30), at(0))
        .await
        .unwrap();
    assert_eq!((totals.today, totals.all_time), (15, 55));
    assert_eq!(totals.all_time_tokens, 16);
}

#[tokio::test]
async fn a_stops_interrupt_keeps_its_cost_but_is_not_a_turn() {
    let (_dir, store) = seeded().await;
    let lead = process(&store, 1, Role::AreaLead, Some(21)).await;
    let failed = |reported: u64| TurnTotals {
        reported_micro_usd: reported,
        input_tokens: 7,
        failed: true,
        ..TurnTotals::default()
    };
    turn(&store, lead, 100, 1_000).await;
    // A failed turn of a running worker is one of its turns.
    store
        .write(async |tx| agents::record_turn(tx, lead, failed(130), at(2_000)).await)
        .await
        .unwrap();
    store
        .write(async |tx| {
            agents::set_worker_state(tx, lead, WorkerState::Stopping, at(2_500)).await?;
            agents::record_turn(tx, lead, failed(150), at(3_000)).await
        })
        .await
        .unwrap();
    let flags = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT cost_micro_usd, failed, interrupted FROM worker_turns WHERE worker_process_id = ? ORDER BY id",
    )
    .bind(lead)
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(flags, [(100, 0, 0), (30, 1, 0), (20, 1, 1)]);
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(
        (groups[0].turns, groups[0].cost_micro_usd),
        (2, 150),
        "the interrupt's cost counts, its turn does not"
    );
    assert_eq!(
        groups[0].tokens.input, 10,
        "a failed turn adds its tokens; an interrupt adds none, as it adds no turn"
    );
    assert_eq!(groups[0].coverage.interrupted, 1);
    assert_eq!(groups[0].coverage.cost_reports, 3);
    let refused = exec(
        &store,
        &format!(
            "INSERT INTO worker_turns (worker_process_id, role, area_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES ({lead}, 'area_lead', 21, 0, 0, 0, 0, 0, 0, 1, 0)"
        ),
    )
    .await;
    assert!(refused.is_err(), "only a failed turn is an interrupt");
}

/// An author whose proposal got a request for changes, idle between turns, with a build turn recorded before the usage measurements.
const REWORK: &str = "
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, idle_since)
    VALUES (1, 4, 'task_worker', 21, 's-4', 'idle', 'human:ana', 0, 5);
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (1, 2);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h', 't', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at)
    VALUES (1, 1, 2, 4, 'task', '.fold/ws/t-2', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at)
    VALUES (1, 1, 1, 2, 1, 't2', 'm', 'author', 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at)
    VALUES (9, 1, 1, 1, 't2', 1, 'author', 0);
INSERT INTO reviews (version_id, reviewer_worker_id, verdict, body, created_at) VALUES (9, 3, 'request_changes', 'revise', 15);
INSERT INTO worker_turns (worker_process_id, role, area_id, task_id, cost_micro_usd, input_tokens, output_tokens,
                          cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, phase)
    VALUES (1, 'task_worker', 21, 2, 90, 1, 2, 3, 4, 0, 0, 1, 'build');
";

#[tokio::test]
async fn turns_from_before_usage_measurements_keep_their_counts_and_an_old_author_gets_its_rework_cause()
 {
    let upgraded = crate::common::upgraded(124, &format!("{ROWS}{REWORK}")).await;
    let store = &upgraded.store;
    let old = sqlx::query_as::<_, (Option<i64>, Option<String>)>(
        "SELECT thinking_tokens, rework_cause FROM worker_turns",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(old, [(None, None)]);
    assert_eq!(
        count(store, "SELECT count(*) FROM worker_turn_models").await,
        0
    );
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!((groups[0].turns, groups[0].cost_micro_usd), (1, 90));

    // The replaced start trigger reads the cause for a worker row from before it.
    store
        .write(async |tx| agents::mark_worker_working(tx, 1).await)
        .await
        .unwrap();
    let cause = sqlx::query_scalar::<_, Option<String>>(
        "SELECT turn_rework_cause FROM worker_processes WHERE id = 1",
    )
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(cause.as_deref(), Some("changes"));
    turn(store, 1, 40, 30).await;
    let causes = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT phase, rework_cause FROM worker_turns ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(
        causes,
        [
            ("build".to_owned(), None),
            ("rework".to_owned(), Some("changes".to_owned()))
        ]
    );
}

#[tokio::test]
async fn turns_from_before_context_sizes_read_as_unreported() {
    let upgraded = crate::common::upgraded(136, &format!("{ROWS}{REWORK}")).await;
    let store = &upgraded.store;
    let sizes = sqlx::query_as::<_, (i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>)>(
        "SELECT cache_write_tokens, first_context_tokens, peak_context_tokens, cache_write_5m_tokens, cache_write_1h_tokens
         FROM worker_turns",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(sizes, [(4, None, None, None, None)]);
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    assert_eq!(groups[0].tokens.cache_write, 4);
}
