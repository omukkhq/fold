#![cfg(test)]

use fold_core::Timestamp;
use fold_core::accounts::AccountName;
use fold_store::agents as selections;

#[tokio::test]
async fn a_project_from_before_saved_selections_names_no_previous_login_and_keeps_its_proven_launches()
 {
    // A worker whose current launch ran a turn that succeeded, and one whose launch has no turn yet.
    let rows = "
        INSERT INTO agents (id, name, created_at) VALUES (1, 'review-lead', 0), (2, 'builder', 0);
        INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at)
            VALUES (1, 1, 'review_lead', 's1', 'starting', 'main', 10),
                   (2, 2, 'reviewer', 's2', 'starting', 'main', 10);
        INSERT INTO worker_session_routes (id, worker_process_id, session_id, started_at, account)
            VALUES (5, 1, 's1', 10, 'default'), (6, 2, 's2', 10, 'default');
        INSERT INTO worker_turns (worker_process_id, role, cost_micro_usd, input_tokens, output_tokens,
                                  cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, launch_id)
            VALUES (1, 'review_lead', 10, 1, 1, 0, 0, 0, 0, 20, 5);
    ";
    let upgraded = crate::common::upgraded(131, rows).await;
    let store = &upgraded.store;
    assert!(
        selections::latest_selections(store.read())
            .await
            .unwrap()
            .is_empty()
    );
    let proven = selections::proven_launches(store.read()).await.unwrap();
    assert_eq!(proven.into_iter().collect::<Vec<_>>(), [1]);

    let work = AccountName::parse("work").unwrap();
    let at = Timestamp::from_millis(30).unwrap();
    store
        .write(async |tx| {
            selections::record_selection(tx, "anthropic", None, &work, "human:ana", at).await
        })
        .await
        .unwrap();
    let latest = selections::latest_selections(store.read()).await.unwrap();
    assert_eq!(
        latest
            .iter()
            .map(|row| (
                row.provider.as_str(),
                row.old_account.clone(),
                row.new_account.clone()
            ))
            .collect::<Vec<_>>(),
        [("anthropic", None, work)]
    );
}
