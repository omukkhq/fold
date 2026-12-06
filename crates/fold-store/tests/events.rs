use std::collections::BTreeSet;

use fold_core::events::types;
use fold_core::{
    AgentEventFacts, AgentName, EventActor, EventFilter, EventType, MessageId, NewEvent,
    ProposalId, RevisionId, TaskId, Timestamp, WorkspaceId, concerns,
};
use fold_store::testing::{TestProject, assert_append_only};
use fold_store::{StoreError, events};
use serde_json::json;
use sqlx::Row;

#[cfg(test)]
fn task(n: u32) -> TaskId {
    TaskId::from_number(n).unwrap()
}

#[cfg(test)]
fn new_event(event_type: EventType) -> NewEvent {
    NewEvent::new(event_type, EventActor::parse("frontend").unwrap()).unwrap()
}

#[cfg(test)]
async fn append_all(project: &TestProject, batch: Vec<NewEvent>) -> Vec<u64> {
    let now = project.now();
    project
        .store()
        .write(async |tx| {
            let mut seqs = Vec::new();
            for event in &batch {
                seqs.push(events::append(tx, event, now).await?.seq);
            }
            Ok::<_, StoreError>(seqs)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn append_stores_the_reason_in_its_own_column_and_leaves_data_as_given() {
    let project = TestProject::new().await;
    let with = new_event(types::WORKSPACE_WATCH_DEGRADED)
        .reason("watch_limit")
        .data(json!({"reason": "watch_limit"}))
        .unwrap();
    append_all(&project, vec![with, new_event(types::TASK_CREATED)]).await;
    let rows: Vec<(Option<String>, String)> =
        sqlx::query_as("SELECT reason, data FROM events ORDER BY seq")
            .fetch_all(project.store().read())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            (
                Some("watch_limit".to_owned()),
                r#"{"reason":"watch_limit"}"#.to_owned()
            ),
            (None, "{}".to_owned()),
        ]
    );
}

#[tokio::test]
async fn append_returns_increasing_seq_and_the_stored_event() {
    let project = TestProject::new().await;
    assert_eq!(events::head_seq(project.store().read()).await.unwrap(), 0);
    let full = new_event(types::TASK_STATUS_CHANGED)
        .task(task(12))
        .proposal(ProposalId::from_number(3).unwrap())
        .workspace(WorkspaceId::from_number(4).unwrap())
        .revision(RevisionId::from_number(5).unwrap())
        .data(json!({"to": "review"}))
        .unwrap();
    let seqs = append_all(&project, vec![full.clone(), new_event(types::TASK_CREATED)]).await;
    assert_eq!(seqs, vec![1, 2]);
    let more = append_all(&project, vec![new_event(types::TASK_UPDATED)]).await;
    assert_eq!(more, vec![3]);
    assert_eq!(events::head_seq(project.store().read()).await.unwrap(), 3);

    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(
        stored.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(stored[0].event_type, types::TASK_STATUS_CHANGED);
    assert_eq!(stored[0].actor.as_str(), "frontend");
    assert_eq!(stored[0].task, full.task);
    assert_eq!(stored[0].proposal, full.proposal);
    assert_eq!(stored[0].workspace, full.workspace);
    assert_eq!(stored[0].revision, full.revision);
    assert_eq!(stored[0].data, json!({"to": "review"}));
    assert_eq!(stored[0].created_at, project.now());
    assert_eq!(stored[1].task, None);
    assert_eq!(stored[1].data, json!({}));

    let after_one = events::read_after(project.store().read(), 1, &EventFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(
        after_one.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    let limited = events::read_after(project.store().read(), 0, &EventFilter::default(), 2)
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
}

#[tokio::test]
async fn after_pages_every_type_in_seq_order() {
    let project = TestProject::new().await;
    let batch = vec![
        new_event(types::TASK_CREATED),
        new_event(types::TASK_UPDATED).task(task(1)),
        new_event(types::TASK_STATUS_CHANGED),
        new_event(types::TASK_CREATED),
    ];
    append_all(&project, batch).await;
    let pool = project.store().read();
    let seqs = |events: Vec<fold_core::Event>| events.iter().map(|e| e.seq).collect::<Vec<_>>();
    assert_eq!(seqs(events::after(pool, 0, 2).await.unwrap()), vec![1, 2]);
    assert_eq!(seqs(events::after(pool, 2, 2).await.unwrap()), vec![3, 4]);
    assert_eq!(
        seqs(events::after(pool, 4, 2).await.unwrap()),
        Vec::<u64>::new()
    );
    assert_eq!(
        seqs(events::after(pool, 1, 10).await.unwrap()),
        vec![2, 3, 4]
    );
}

#[tokio::test]
async fn events_are_refused_an_update_and_a_delete() {
    let project = TestProject::new().await;
    append_all(&project, vec![new_event(types::TASK_CREATED)]).await;
    assert_append_only(project.store(), "events").await;
}

#[tokio::test]
async fn a_rolled_back_append_consumes_no_seq() {
    let project = TestProject::new().await;
    let rolled_back = project
        .store()
        .write(async |tx| {
            events::append(tx, &new_event(types::TASK_CREATED), project.now()).await?;
            Err::<(), _>(StoreError::Invalid("stop"))
        })
        .await;
    assert!(rolled_back.is_err());
    assert_eq!(events::head_seq(project.store().read()).await.unwrap(), 0);
    let seqs = append_all(&project, vec![new_event(types::TASK_CREATED)]).await;
    assert_eq!(seqs, vec![1]);
}

#[tokio::test]
async fn filters_by_type_task_and_proposal() {
    let project = TestProject::new().await;
    let proposal = ProposalId::from_number(7).unwrap();
    append_all(
        &project,
        vec![
            new_event(types::TASK_CREATED).task(task(1)),
            new_event(types::TASK_UPDATED).task(task(1)),
            new_event(types::TASK_CREATED).task(task(2)),
            new_event(types::PROPOSAL_OPENED)
                .task(task(2))
                .proposal(proposal),
            new_event(types::REVIEW_SUBMITTED).proposal(proposal),
            new_event(types::MAIN_ADVANCED),
        ],
    )
    .await;
    let pool = project.store().read();
    let seqs = |filter: EventFilter| async move {
        events::read_after(pool, 0, &filter, 100)
            .await
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        seqs(EventFilter {
            types: vec![types::TASK_CREATED],
            ..EventFilter::default()
        })
        .await,
        vec![1, 3]
    );
    assert_eq!(
        seqs(EventFilter {
            types: vec![types::TASK_UPDATED, types::MAIN_ADVANCED],
            ..EventFilter::default()
        })
        .await,
        vec![2, 6]
    );
    assert_eq!(
        seqs(EventFilter {
            task: Some(task(2)),
            ..EventFilter::default()
        })
        .await,
        vec![3, 4]
    );
    assert_eq!(
        seqs(EventFilter {
            proposal: Some(proposal),
            ..EventFilter::default()
        })
        .await,
        vec![4, 5]
    );
    assert_eq!(
        seqs(EventFilter {
            types: vec![types::TASK_CREATED],
            task: Some(task(2)),
            proposal: None,
        })
        .await,
        vec![3]
    );
    assert!(
        seqs(EventFilter {
            task: Some(task(99)),
            ..EventFilter::default()
        })
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn newest_for_proposal_reads_the_proposal_and_types_newest_first_before_a_seq() {
    let project = TestProject::new().await;
    let proposal = ProposalId::from_number(7).unwrap();
    let other = ProposalId::from_number(8).unwrap();
    append_all(
        &project,
        vec![
            new_event(types::CHECKS_FINISHED).proposal(proposal),
            new_event(types::REVIEW_SUBMITTED).proposal(proposal),
            new_event(types::INTEGRATION_CONFLICTED).proposal(other),
            new_event(types::INTEGRATION_CONFLICTED).proposal(proposal),
            new_event(types::CHECKS_FINISHED).proposal(proposal),
            new_event(types::MAIN_ADVANCED),
        ],
    )
    .await;
    let pool = project.store().read();
    let handoffs = [types::INTEGRATION_CONFLICTED, types::CHECKS_FINISHED];
    let seqs = |before: Option<u64>, limit: usize| async move {
        events::newest_for_proposal(pool, proposal, &handoffs, before, limit)
            .await
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>()
    };
    assert_eq!(seqs(None, 100).await, vec![5, 4, 1]);
    assert_eq!(seqs(None, 2).await, vec![5, 4]);
    assert_eq!(seqs(Some(4), 100).await, vec![1]);
    assert!(seqs(Some(1), 100).await.is_empty());
    assert!(
        events::newest_for_proposal(pool, proposal, &[], None, 100)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_event_for_a_task_without_a_row_is_accepted() {
    let project = TestProject::new().await;
    let tasks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE number = 12")
        .fetch_one(project.store().read())
        .await
        .unwrap();
    assert_eq!(tasks, 0);
    append_all(
        &project,
        vec![new_event(types::TASK_DELETED).task(task(12))],
    )
    .await;
    let stored = events::read_after(project.store().read(), 0, &EventFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(stored[0].task, Some(task(12)));
}

#[tokio::test]
async fn append_refuses_live_types_and_non_object_data() {
    let project = TestProject::new().await;
    let mut live = new_event(types::TASK_CREATED);
    live.event_type = types::WORKSPACE_CHANGED;
    let mut scalar = new_event(types::TASK_CREATED);
    scalar.data = json!(5);
    for bad in [live, scalar] {
        let result = project
            .store()
            .write(async |tx| events::append(tx, &bad, project.now()).await)
            .await;
        assert!(matches!(result, Err(StoreError::Invalid(_))), "{result:?}");
    }
    assert_eq!(events::head_seq(project.store().read()).await.unwrap(), 0);
}

#[tokio::test]
async fn newest_by_agent_reads_the_agent_and_its_children_only() {
    let project = TestProject::new().await;
    let by = |actor: &str| {
        NewEvent::new(types::TASK_UPDATED, EventActor::parse(actor).unwrap()).unwrap()
    };
    let batch = [
        "fe",
        "fe-two",
        "fe/ui",
        "fed",
        "fe-two/ui",
        "fe/ui/deep",
        "fold",
        "fe",
    ]
    .map(by)
    .to_vec();
    append_all(&project, batch).await;
    let agent = fold_core::AgentName::parse("fe").unwrap();
    let newest = events::newest_by_agent(project.store().read(), &agent, 10)
        .await
        .unwrap();
    let seen: Vec<(u64, &str)> = newest.iter().map(|e| (e.seq, e.actor.as_str())).collect();
    assert_eq!(
        seen,
        [(8, "fe"), (6, "fe/ui/deep"), (3, "fe/ui"), (1, "fe")]
    );
    let two = events::newest_by_agent(project.store().read(), &agent, 2)
        .await
        .unwrap();
    assert_eq!(two.iter().map(|e| e.seq).collect::<Vec<_>>(), [8, 6]);
}

#[tokio::test]
async fn newest_for_task_of_types_reads_the_task_and_types_newest_first_before_a_seq() {
    let project = TestProject::new().await;
    append_all(
        &project,
        vec![
            new_event(types::CHECKS_FINISHED).task(task(7)),
            new_event(types::TASK_UPDATED).task(task(7)),
            new_event(types::PROPOSAL_OPENED).task(task(8)),
            new_event(types::PROPOSAL_OPENED).task(task(7)),
            new_event(types::CHECKS_FINISHED),
            new_event(types::CHECKS_FINISHED).task(task(7)),
            new_event(types::MAIN_ADVANCED),
            new_event(types::CHECKS_FINISHED).task(task(8)),
        ],
    )
    .await;
    let pool = project.store().read();
    let wanted = [types::CHECKS_FINISHED, types::PROPOSAL_OPENED];
    let seqs = |of: TaskId, before: Option<u64>, limit: usize| async move {
        events::newest_for_task_of_types(pool, of, &wanted, before, limit)
            .await
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>()
    };
    assert_eq!(seqs(task(7), None, 100).await, [6, 4, 1]);
    assert_eq!(seqs(task(7), None, 2).await, [6, 4]);
    assert_eq!(seqs(task(7), Some(4), 100).await, [1]);
    assert!(seqs(task(7), Some(1), 100).await.is_empty());
    assert_eq!(seqs(task(8), None, 100).await, [8, 3]);
    assert!(seqs(task(99), None, 100).await.is_empty());
    assert!(
        events::newest_for_task_of_types(pool, task(7), &[], None, 100)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn newest_for_task_of_types_caps_the_page_at_one_thousand() {
    let project = TestProject::new().await;
    let batch = (0..1005)
        .map(|_| new_event(types::TASK_UPDATED).task(task(1)))
        .collect();
    append_all(&project, batch).await;
    let read = |before: Option<u64>| {
        events::newest_for_task_of_types(
            project.store().read(),
            task(1),
            &[types::TASK_UPDATED],
            before,
            5000,
        )
    };
    let page = read(None).await.unwrap();
    assert_eq!(page.len(), events::MAX_PAGE);
    let rest = read(Some(page.last().unwrap().seq)).await.unwrap();
    assert_eq!(rest.len(), 5);
}

#[tokio::test]
async fn the_newest_reads_of_a_task_and_of_a_proposal_use_their_index() {
    let project = TestProject::new().await;
    for (column, index) in [
        ("task_id", "events_task_seq"),
        ("proposal_id", "events_proposal_seq"),
    ] {
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT seq, type, actor, task_id, proposal_id, workspace_id, revision_id, data, created_at FROM events WHERE {column} = ?1 AND type IN (SELECT value FROM json_each(?2)) AND seq < ?3 ORDER BY seq DESC LIMIT ?4"
        );
        let plan = sqlx::query(sqlx::AssertSqlSafe(sql))
            .fetch_all(project.store().read())
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join(" | ");
        println!("{column}: {plan}");
        let search = format!("SEARCH events USING INDEX {index} ({column}=? AND seq<?)");
        assert!(plan.starts_with(&search), "{plan}");
    }
}

#[tokio::test]
async fn read_after_caps_the_page_at_one_thousand() {
    let project = TestProject::new().await;
    let batch = (0..1005).map(|_| new_event(types::TASK_UPDATED)).collect();
    append_all(&project, batch).await;
    let page = events::read_after(project.store().read(), 0, &EventFilter::default(), 5000)
        .await
        .unwrap();
    assert_eq!(page.len(), events::MAX_PAGE);
    let rest = events::read_after(
        project.store().read(),
        page.last().unwrap().seq,
        &EventFilter::default(),
        5000,
    )
    .await
    .unwrap();
    assert_eq!(rest.len(), 5);
}

#[tokio::test]
async fn rows_that_do_not_parse_are_reported_as_corrupt() {
    let columns = [
        ("type", "'task.exploded', 'fold', '{}'", "events.type"),
        ("task_id", "'task.created', 'fold', '{}'", "events.task_id"),
        ("actor", "'task.created', 'bad actor', '{}'", "events.actor"),
    ];
    for (column, values, expected) in columns {
        let project = TestProject::new().await;
        let task_id = if column == "task_id" { "0" } else { "NULL" };
        let sql = format!(
            "INSERT INTO events (type, actor, data, task_id, created_at) VALUES ({values}, {task_id}, 0)"
        );
        project
            .store()
            .write(async |tx| {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(tx.conn())
                    .await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let error = events::read_after(project.store().read(), 0, &EventFilter::default(), 10)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, StoreError::Corrupt(found) if *found == expected),
            "{error:?}"
        );
    }
}

#[cfg(test)]
fn by(event_type: EventType, actor: &str) -> NewEvent {
    NewEvent::new(event_type, EventActor::parse(actor).unwrap()).unwrap()
}

#[cfg(test)]
fn proposal(n: u32) -> ProposalId {
    ProposalId::from_number(n).unwrap()
}

#[cfg(test)]
async fn exec(project: &TestProject, sql: &str) {
    project
        .store()
        .write(async |tx| {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await
                .map_err(StoreError::from)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn count_concerning_counts_what_concerns_holds_and_stops_at_its_cap() {
    let project = TestProject::new().await;
    let agent = AgentName::parse("fe").unwrap();
    let mut facts = AgentEventFacts::new(agent.clone());
    facts.claimed.insert(task(1));
    facts.prerequisites.insert(task(2));
    facts.authored.insert(proposal(3));
    facts.reviewing.insert(proposal(4));
    let batch = vec![
        by(types::TASK_UPDATED, "be").task(task(1)),
        by(types::TASK_UPDATED, "be").task(task(2)),
        by(types::TASK_UPDATED, "be").task(task(5)),
        by(types::REVIEW_SUBMITTED, "be").proposal(proposal(3)),
        by(types::REVIEW_SUBMITTED, "human:ana").proposal(proposal(4)),
        by(types::REVIEW_SUBMITTED, "be").proposal(proposal(6)),
        by(types::MAIN_ADVANCED, "fold"),
        by(types::TASK_UPDATED, "fe").task(task(1)),
        by(types::TASK_UPDATED, "fe/ui").task(task(1)),
        by(types::TASK_UPDATED, "fe-two").task(task(1)),
        by(types::MAIN_ADVANCED, "fe"),
    ];
    append_all(&project, batch).await;
    let stored = events::after(project.store().read(), 0, 100).await.unwrap();
    let tasks: BTreeSet<TaskId> = facts.claimed.union(&facts.prerequisites).copied().collect();
    let proposals: BTreeSet<ProposalId> = facts.authored.union(&facts.reviewing).copied().collect();
    let count = |after: u64, cap: u64| {
        let (agent, tasks, proposals) = (agent.clone(), tasks.clone(), proposals.clone());
        let store = project.store().clone();
        async move {
            events::count_concerning(
                store.read(),
                after,
                &agent,
                &tasks,
                &proposals,
                &[types::MAIN_ADVANCED],
                cap,
            )
            .await
            .unwrap()
        }
    };
    for after in [0, 4, 9, 11] {
        let expected = stored
            .iter()
            .filter(|event| event.seq > after && concerns(event, &facts))
            .count();
        assert_eq!(count(after, 1000).await, expected as u64, "after {after}");
    }
    assert_eq!(count(0, 1000).await, 6);
    assert_eq!(count(0, 2).await, 2);

    let backlog = (0..1500)
        .map(|_| by(types::MAIN_ADVANCED, "fold"))
        .collect();
    append_all(&project, backlog).await;
    assert_eq!(
        count(0, 101).await,
        101,
        "the count stops at its cap however long the backlog is"
    );
}

#[tokio::test]
async fn count_concerning_leaves_lifecycle_events_out() {
    let project = TestProject::new().await;
    let agent = AgentName::parse("fe").unwrap();
    let mut facts = AgentEventFacts::new(agent.clone());
    facts.claimed.insert(task(1));
    facts.authored.insert(proposal(3));
    let mut batch: Vec<NewEvent> = fold_core::LIFECYCLE
        .iter()
        .map(|name| by(EventType::parse(name).unwrap(), "be").task(task(1)))
        .collect();
    batch.push(by(types::SESSION_STARTED, "be").proposal(proposal(3)));
    batch.push(by(types::MAIN_ADVANCED, "fold"));
    batch.push(by(types::TASK_UPDATED, "be").task(task(1)));
    batch.push(by(types::CLAIM_RELEASED, "be").task(task(1)));
    batch.push(by(types::REVIEW_SUBMITTED, "be").proposal(proposal(3)));
    append_all(&project, batch).await;
    let stored = events::after(project.store().read(), 0, 1000)
        .await
        .unwrap();
    let tasks = BTreeSet::from([task(1)]);
    let proposals = BTreeSet::from([proposal(3)]);
    let lifecycle_types = [types::SESSION_STARTED, types::CLAIM_ACQUIRED];
    let count = async |wanted: &[EventType]| {
        events::count_concerning(
            project.store().read(),
            0,
            &agent,
            &tasks,
            &proposals,
            wanted,
            1000,
        )
        .await
        .unwrap()
    };
    let expected = stored
        .iter()
        .filter(|event| concerns(event, &facts))
        .count() as u64;
    assert_eq!(expected, 4);
    assert_eq!(count(&[types::MAIN_ADVANCED]).await, expected);
    assert_eq!(
        count(&[types::MAIN_ADVANCED, lifecycle_types[0], lifecycle_types[1]]).await,
        expected,
        "a lifecycle type named in `types` is still left out"
    );
}

#[cfg(test)]
fn reach(agent_id: i64) -> events::Reach<'static> {
    events::Reach {
        agent_id,
        message_types: &[types::MESSAGE_SENT],
        own_types: &[types::MESSAGE_ACKNOWLEDGED],
        wake: None,
        wake_types: &[],
    }
}

#[tokio::test]
async fn read_reaching_selects_the_wake_types_past_the_filter() {
    let project = TestProject::new().await;
    let seqs = append_all(
        &project,
        vec![
            by(types::REQUEST_CREATED, "human:ana"),
            by(types::TASK_UPDATED, "be").task(task(1)),
            by(types::REQUEST_RELEASED, "be"),
            by(types::REQUEST_CLAIMED, "be"),
            by(types::TASK_STATUS_CHANGED, "fold").task(task(1)),
        ],
    )
    .await;
    let filter = EventFilter {
        types: vec![types::TASK_STATUS_CHANGED],
        ..EventFilter::default()
    };
    let read = async |reach: events::Reach<'_>| -> Vec<u64> {
        events::read_reaching(project.store().read(), 0, &filter, reach, 10)
            .await
            .unwrap()
            .iter()
            .map(|event| event.seq)
            .collect()
    };
    assert_eq!(read(reach(1)).await, [seqs[4]]);
    let woken = events::Reach {
        wake_types: &[types::REQUEST_CREATED, types::REQUEST_RELEASED],
        ..reach(1)
    };
    assert_eq!(read(woken).await, [seqs[0], seqs[2], seqs[4]]);
}

#[tokio::test]
async fn read_reaching_keeps_a_message_event_only_for_an_agent_whose_worker_receives_it() {
    let project = TestProject::new().await;
    exec(
        &project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'fe', 0), (2, 'be', 0);
         INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'fe', 0), (2, 2, 'be', 0);
         INSERT INTO messages (number, thread_id, sender_kind, sender_human, body, created_at)
         VALUES (1, 1, 'human', 'ana', 'one', 0), (2, 2, 'human', 'ana', 'two', 0);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as)
         SELECT m.id, 2, 'agent' FROM messages m WHERE m.number = 1;
         INSERT INTO message_recipients (message_id, worker_id, addressed_as)
         SELECT m.id, 1, 'agent' FROM messages m WHERE m.number = 2;",
    )
    .await;
    let to_be = MessageId::from_number(1).unwrap();
    let to_fe = MessageId::from_number(2).unwrap();
    let mut batch: Vec<NewEvent> = (0..1200)
        .map(|_| by(types::MESSAGE_SENT, "human:ana").message(to_be))
        .collect();
    batch.push(by(types::TASK_UPDATED, "be").task(task(1)));
    batch.push(by(types::MESSAGE_ACKNOWLEDGED, "be").message(to_be));
    batch.push(by(types::MESSAGE_SENT, "human:ana").message(to_fe));
    let seqs = append_all(&project, batch).await;
    let page = events::read_reaching(
        project.store().read(),
        0,
        &EventFilter::default(),
        reach(1),
        100,
    )
    .await
    .unwrap();
    let read: Vec<u64> = page.iter().map(|event| event.seq).collect();
    assert_eq!(
        read,
        [seqs[1200], seqs[1202]],
        "one read passes the 1200 messages to another agent"
    );
    let backend = events::read_reaching(
        project.store().read(),
        seqs[1199],
        &EventFilter::default(),
        reach(2),
        2,
    )
    .await
    .unwrap();
    let read: Vec<u64> = backend.iter().map(|event| event.seq).collect();
    assert_eq!(read, [seqs[1200], seqs[1201]]);

    exec(
        &project,
        "INSERT INTO message_recipients (message_id, worker_id, addressed_as)
         SELECT m.id, 1, 'agent' FROM messages m WHERE m.number = 1;",
    )
    .await;
    let acked = append_all(
        &project,
        vec![by(types::MESSAGE_ACKNOWLEDGED, "be/sub").message(to_be)],
    )
    .await;
    let reach = async |agent: i64| -> Vec<u64> {
        events::read_reaching(
            project.store().read(),
            seqs[1202],
            &EventFilter::default(),
            reach(agent),
            10,
        )
        .await
        .unwrap()
        .iter()
        .map(|event| event.seq)
        .collect()
    };
    assert_eq!(
        reach(2).await,
        acked,
        "the acknowledging agent's subworker counts"
    );
    assert!(
        reach(1).await.is_empty(),
        "another recipient of the acknowledged message is not woken"
    );
}

#[tokio::test]
async fn read_reaching_selects_a_message_to_the_waking_worker_past_the_filter() {
    let project = TestProject::new().await;
    exec(
        &project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'be', 0), (2, 'fe', 0);
         INSERT INTO workers (id, agent_id, name, parent_worker_id, created_at)
         VALUES (1, 1, 'be', NULL, 0), (2, 1, 'be/sub', 1, 0), (3, 2, 'fe', NULL, 0);
         INSERT INTO messages (number, thread_id, sender_kind, sender_human, body, created_at)
         VALUES (1, 1, 'human', 'ana', 'one', 0), (2, 2, 'human', 'ana', 'two', 0),
                (3, 3, 'human', 'ana', 'three', 0);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as)
         SELECT m.id, CASE m.number WHEN 1 THEN 1 WHEN 2 THEN 2 ELSE 3 END, 'worker' FROM messages m;",
    )
    .await;
    let seqs = append_all(
        &project,
        vec![
            by(types::MESSAGE_SENT, "human:ana").message(MessageId::from_number(1).unwrap()),
            by(types::MESSAGE_SENT, "human:ana").message(MessageId::from_number(2).unwrap()),
            by(types::MESSAGE_SENT, "human:ana").message(MessageId::from_number(3).unwrap()),
            by(types::MAIN_ADVANCED, "fold"),
        ],
    )
    .await;
    let filter = EventFilter {
        types: vec![types::PROPOSAL_OPENED],
        ..EventFilter::default()
    };
    let read = async |agent_id: i64, worker_id: i64| -> Vec<u64> {
        let reach = events::Reach {
            wake: Some(events::MessageWake {
                event_type: types::MESSAGE_SENT,
                worker_id,
                since: Timestamp::from_millis(0).unwrap(),
                skip_no_reply: false,
            }),
            ..reach(agent_id)
        };
        events::read_reaching(project.store().read(), 0, &filter, reach, 10)
            .await
            .unwrap()
            .iter()
            .map(|event| event.seq)
            .collect()
    };
    assert_eq!(
        read(1, 1).await,
        [seqs[0]],
        "only the worker's own row, never one of another row of its agent"
    );
    assert_eq!(read(2, 3).await, [seqs[2]]);
    let unwoken = events::read_reaching(project.store().read(), 0, &filter, reach(1), 10)
        .await
        .unwrap();
    assert!(unwoken.is_empty(), "without a wake the filter decides");
}

#[tokio::test]
async fn read_reaching_wakes_only_for_an_unread_message_the_worker_did_not_send() {
    let project = TestProject::new().await;
    exec(
        &project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'be', 0);
         INSERT INTO workers (id, agent_id, name, parent_worker_id, created_at)
         VALUES (1, 1, 'be', NULL, 0), (2, 1, 'be/sub', 1, 0);
         INSERT INTO messages (number, thread_id, sender_kind, sender_human, body, created_at)
         VALUES (1, 1, 'human', 'ana', 'read', 0), (2, 2, 'human', 'ana', 'acknowledged', 0),
                (3, 3, 'human', 'ana', 'to itself', 0), (4, 4, 'human', 'ana', 'to its child', 0),
                (5, 5, 'human', 'ana', 'from its child', 0), (6, 6, 'human', 'ana', 'new', 0);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as, delivered_at, acked_at)
         SELECT m.id, CASE m.number WHEN 4 THEN 2 ELSE 1 END, 'worker',
                CASE m.number WHEN 1 THEN 5 END, CASE m.number WHEN 2 THEN 5 END
         FROM messages m;",
    )
    .await;
    let message = |n: u32| MessageId::from_number(n).unwrap();
    let seqs = append_all(
        &project,
        vec![
            by(types::MESSAGE_SENT, "human:ana").message(message(1)),
            by(types::MESSAGE_SENT, "human:ana").message(message(2)),
            by(types::MESSAGE_SENT, "be").message(message(3)),
            by(types::MESSAGE_SENT, "be").message(message(4)),
            by(types::MESSAGE_SENT, "be/sub").message(message(5)),
            by(types::MESSAGE_SENT, "human:ana").message(message(6)),
        ],
    )
    .await;
    let filter = EventFilter {
        types: vec![types::PROPOSAL_OPENED],
        ..EventFilter::default()
    };
    let read_since = async |worker_id: i64, since: i64| -> Vec<u64> {
        let reach = events::Reach {
            wake: Some(events::MessageWake {
                event_type: types::MESSAGE_SENT,
                worker_id,
                since: Timestamp::from_millis(since).unwrap(),
                skip_no_reply: false,
            }),
            ..reach(1)
        };
        events::read_reaching(project.store().read(), 0, &filter, reach, 10)
            .await
            .unwrap()
            .iter()
            .map(|event| event.seq)
            .collect()
    };
    assert_eq!(
        read_since(1, 6).await,
        [seqs[4], seqs[5]],
        "a read, an acknowledged, an own message and one to another row of the agent never wake the worker"
    );
    assert_eq!(
        read_since(1, 5).await,
        [seqs[0], seqs[4], seqs[5]],
        "a message delivered in the millisecond the wait started wakes it"
    );
    assert_eq!(
        read_since(1, 4).await,
        [seqs[0], seqs[4], seqs[5]],
        "a message delivered after the wait started still wakes it"
    );
}

/// Worker 1 of agent 1 and three messages to it from ana, with their `message.sent` seqs: m-1 a notice delivered and acknowledged at 5, m-2 delivered at 2 and acknowledged at 3, m-3 neither.
#[cfg(test)]
async fn acknowledged_rows(project: &TestProject) -> Vec<u64> {
    exec(
        project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'be', 0);
         INSERT INTO workers (id, agent_id, name, parent_worker_id, created_at)
         VALUES (1, 1, 'be', NULL, 0);
         INSERT INTO messages (number, thread_id, sender_kind, sender_human, body, created_at)
         VALUES (1, 1, 'human', 'ana', 'given whole', 0), (2, 2, 'human', 'ana', 'old', 0),
                (3, 3, 'human', 'ana', 'new', 0);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as, delivered_at, acked_at)
         SELECT m.id, 1, 'worker',
                CASE m.number WHEN 1 THEN 5 WHEN 2 THEN 2 END,
                CASE m.number WHEN 1 THEN 5 WHEN 2 THEN 3 END
         FROM messages m;",
    )
    .await;
    let message = |n: u32| MessageId::from_number(n).unwrap();
    append_all(
        project,
        (1..=3)
            .map(|n| by(types::MESSAGE_SENT, "human:ana").message(message(n)))
            .collect(),
    )
    .await
}

/// The seqs that a wait of worker 1 started at `since` keeps, by `read_reaching` and by `waiting_messages`, which must agree.
#[cfg(test)]
async fn woken_since(project: &TestProject, seqs: &[u64], since: i64) -> Vec<u64> {
    let wake = events::MessageWake {
        event_type: types::MESSAGE_SENT,
        worker_id: 1,
        since: Timestamp::from_millis(since).unwrap(),
        skip_no_reply: false,
    };
    let filter = EventFilter {
        types: vec![types::PROPOSAL_OPENED],
        ..EventFilter::default()
    };
    let reach = events::Reach {
        wake: Some(wake),
        ..reach(1)
    };
    let read: Vec<u64> = events::read_reaching(project.store().read(), 0, &filter, reach, 10)
        .await
        .unwrap()
        .iter()
        .map(|event| event.seq)
        .collect();
    let waiting = events::waiting_messages(project.store().read(), seqs, wake)
        .await
        .unwrap();
    let from_waiting: Vec<u64> = waiting
        .iter()
        .map(|id| seqs[id.number() as usize - 1])
        .collect();
    assert_eq!(read, from_waiting, "both queries apply the same wake rule");
    read
}

#[tokio::test]
async fn a_message_acknowledged_inside_the_wait_still_wakes_it() {
    let project = TestProject::new().await;
    let seqs = acknowledged_rows(&project).await;
    let woken = woken_since(&project, &seqs, 4).await;
    assert!(
        woken.contains(&seqs[0]),
        "a notice that gave the message whole during the wait waits in the session until the wait returns: {woken:?}"
    );
    assert!(woken_since(&project, &seqs, 5).await.contains(&seqs[0]));
}

#[tokio::test]
async fn a_message_acknowledged_before_the_wait_does_not_wake_it() {
    let project = TestProject::new().await;
    let seqs = acknowledged_rows(&project).await;
    assert!(!woken_since(&project, &seqs, 4).await.contains(&seqs[1]));
    assert!(
        !woken_since(&project, &seqs, 6).await.contains(&seqs[0]),
        "a later wait never returns again for a message a notice gave in full"
    );
}

#[tokio::test]
async fn an_unacknowledged_message_wakes_the_wait() {
    let project = TestProject::new().await;
    let seqs = acknowledged_rows(&project).await;
    assert_eq!(woken_since(&project, &seqs, 6).await, [seqs[2]]);
    assert_eq!(woken_since(&project, &seqs, 4).await, [seqs[0], seqs[2]]);
}

#[tokio::test]
async fn move_cursor_moves_only_from_where_the_cursor_stands() {
    let project = TestProject::new().await;
    exec(
        &project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'fe', 0)",
    )
    .await;
    exec(
        &project,
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'fe', 0)",
    )
    .await;
    let mv = async |from: u64, to: u64| {
        project
            .store()
            .write(async |tx| events::move_cursor(tx, 1, from, to).await)
            .await
            .unwrap()
    };
    let cursor = async || events::cursor(project.store().read(), 1).await.unwrap();
    assert!(mv(0, 5).await, "no cursor yet stands at 0");
    assert_eq!(cursor().await, 5);
    assert!(!mv(0, 7).await, "another read moved it first");
    assert!(mv(5, 9).await);
    assert!(!mv(5, 12).await);
    assert_eq!(cursor().await, 9);
}

#[tokio::test]
async fn a_no_reply_message_wakes_no_wait_that_skips_it_and_still_counts_as_unread() {
    let project = TestProject::new().await;
    exec(
        &project,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'main', 0);
         INSERT INTO workers (id, agent_id, name, parent_worker_id, created_at)
         VALUES (1, 1, 'main', NULL, 0);
         INSERT INTO messages (number, thread_id, sender_kind, sender_human, body, created_at, no_reply)
         VALUES (1, 1, 'human', 'ana', 'noted', 0, 1), (2, 2, 'human', 'ana', 'act', 0, 0);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as)
         SELECT m.id, 1, 'worker' FROM messages m;",
    )
    .await;
    let message = |n: u32| MessageId::from_number(n).unwrap();
    let seqs = append_all(
        &project,
        vec![
            by(types::MESSAGE_SENT, "human:ana").message(message(1)),
            by(types::MESSAGE_SENT, "human:ana").message(message(2)),
        ],
    )
    .await;
    let filter = EventFilter {
        types: vec![types::PROPOSAL_OPENED],
        ..EventFilter::default()
    };
    let woken = async |skip_no_reply: bool| -> (Vec<u64>, Vec<MessageId>) {
        let wake = events::MessageWake {
            event_type: types::MESSAGE_SENT,
            worker_id: 1,
            since: Timestamp::from_millis(0).unwrap(),
            skip_no_reply,
        };
        let reach = events::Reach {
            wake: Some(wake),
            ..reach(1)
        };
        let read = events::read_reaching(project.store().read(), 0, &filter, reach, 10)
            .await
            .unwrap()
            .iter()
            .map(|event| event.seq)
            .collect();
        let waiting = events::waiting_messages(project.store().read(), &seqs, wake)
            .await
            .unwrap();
        (read, waiting)
    };
    assert_eq!(
        woken(true).await,
        (vec![seqs[1]], vec![message(2)]),
        "a no_reply message does not wake a wait that skips it; a message without the mark does"
    );
    assert_eq!(
        woken(false).await,
        (seqs.clone(), vec![message(1), message(2)]),
        "with the flag off a no_reply message wakes the wait"
    );
    let unfiltered = events::Reach {
        wake: Some(events::MessageWake {
            event_type: types::MESSAGE_SENT,
            worker_id: 1,
            since: Timestamp::from_millis(0).unwrap(),
            skip_no_reply: true,
        }),
        ..reach(1)
    };
    let page: Vec<u64> = events::read_reaching(
        project.store().read(),
        0,
        &EventFilter::default(),
        unfiltered,
        10,
    )
    .await
    .unwrap()
    .iter()
    .map(|event| event.seq)
    .collect();
    assert_eq!(
        page,
        [seqs[1]],
        "the skipped message is not in a page without a filter either"
    );
    let mut conn = project.store().read().acquire().await.unwrap();
    let agent = fold_core::AgentName::parse("main").unwrap();
    assert_eq!(
        fold_store::messages::undelivered_count(&mut *conn, &agent)
            .await
            .unwrap(),
        2,
        "the no_reply message still counts as unread"
    );
}
