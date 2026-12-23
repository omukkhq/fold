use std::collections::BTreeSet;

use crate::common::{count, exec, open};
use fold_store::{Store, StoreError};

const SEED: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'frontend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'frontend', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'frontend', 0, 0), (2, 2, 'two', 'frontend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'frontend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'frontend', 0);
INSERT INTO reviews (id, version_id, reviewer_worker_id, verdict, body, created_at) VALUES (1, 1, 1, 'comment', 'b', 0);
INSERT INTO review_comments (id, number, version_id, review_id, author_worker_id, body, created_at) VALUES (1, 1, 1, 1, 1, 'b', 0);
INSERT INTO integrations (id, number, kind, proposal_id, version_id, result, actor, created_at) VALUES (1, 1, 'proposal', 1, 1, 'succeeded', 'fold', 0);
INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (1, 'integration', 1, 0);
INSERT INTO messages (id, number, thread_id, sender_kind, body, created_at) VALUES (1, 1, 1, 'fold', 'b', 0);
INSERT INTO events (type, actor, data, created_at) VALUES ('task.created', 'fold', '{}', 0);
INSERT INTO review_batches (id, number, holder_worker_id, created_at) VALUES (1, 1, 1, 0);
INSERT INTO review_batch_members (id, batch_id, proposal_id, version_id, position) VALUES (1, 1, 1, 1, 1);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, review_batch_id, state, created_at) VALUES (2, 2, 1, 1, 'review', 'ws/review-rb-1', 1, 1, 'active', 0);
INSERT INTO review_batch_lines (workspace_id, member_id, path, start_line, end_line, member_start_line) VALUES (2, 1, 'a.rs', 1, 1, 1);
INSERT INTO review_batch_comments (id, batch_id, number, body, created_at) VALUES (1, 1, 1, 'b', 0);
INSERT INTO handoffs (agent_id, session_id, body, created_at) VALUES (1, 's', 'b', 0);
INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at) VALUES (1, 1, 'review_lead', 's-1', 'starting', 'human:ana', 0);
INSERT INTO worker_session_routes (worker_process_id, session_id, started_at, account) VALUES (1, 's-1', 0, 'default');
UPDATE worker_processes SET state = 'working' WHERE id = 1;
INSERT INTO worker_permission_questions (id, number, kind, worker_process_id, session_id, request_id, tool, input, created_at) VALUES (1, 1, 'tool', 1, 's-1', 'r-1', 'Bash', '{}', 0), (2, NULL, 'ask', 1, 's-1', 'r-2', 'AskUserQuestion', '{}', 0), (3, 2, 'tool', 1, 's-1', 'r-3', 'Bash', '{}', 0);
INSERT INTO worker_permission_answers (question_id, behavior, answered_by, created_at) VALUES (1, 'allow', 'human:ana', 0);
INSERT INTO worker_permission_closures (question_id, created_at) VALUES (3, 0);
INSERT INTO worker_question_messages (question_id, position, message_id) VALUES (2, 1, 1);
INSERT INTO message_choices (message_id, position, label) VALUES (1, 1, 'Red');
INSERT INTO review_again_requests (version_id, requested_by_human, created_at) VALUES (1, 'ana', 0);
INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human) VALUES (9, 9, 9, 'worker', 1, 'b', 0, 1);
INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (9, 'ana', 'human');
INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at) VALUES (9, 'dismissed', 'human:ana', 0);
INSERT INTO message_ask_notices (ask_id, notice_id, created_at) VALUES (9, 1, 0);
INSERT INTO message_ask_reopens (message_id, reopened_by, after_number, created_at) VALUES (9, 'human:ana', 9, 0);
INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, proposal_id, body, created_at) VALUES (10, 10, 10, 'human', 'ana', 1, 'why', 0);
INSERT INTO message_line_refs (message_id, version_id, path, side, start_line, end_line, excerpt, excerpt_cut) VALUES (10, 1, 'a.rs', 'new', 1, 2, 'a', 0);
INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at) VALUES (11, 11, 11, 'worker', 1, 'two questions', 0);
INSERT INTO message_questions (message_id, position, text) VALUES (11, 1, 'Connected?'), (11, 2, 'Keys?');
INSERT INTO message_question_choices (message_id, question, position, label) VALUES (11, 1, 1, 'Yes'), (11, 1, 2, 'No');
INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at) VALUES (12, 12, 11, 11, 'human', 'ana', 'answers', 0);
INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (12, 11, 1, 'Yes'), (12, 11, 2, 'Mock');
INSERT INTO worker_turns (worker_process_id, role, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES (1, 'review_lead', 10, 0, 0, 0, 0, 0, 0, 0);
INSERT INTO requests (id, number, body, requester, created_at, updated_at) VALUES (1, 1, 'b', 'human:ana', 0, 0), (2, 2, 'b', 'human:ana', 0, 0);
INSERT INTO request_code_refs (request_id, revision_id, path, start_line, end_line, excerpt, excerpt_cut) VALUES (1, 1, 'a.rs', 1, 2, 'a', 0);
INSERT INTO request_code_refs (request_id, version_id, side, path, start_line, end_line, excerpt, excerpt_cut) VALUES (2, 1, 'old', 'a.rs', 3, 3, 'c', 1);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, intent_summary) VALUES (2, 1, 9, 1, 't2', 1, 'frontend', 0, 's');
INSERT INTO proposal_intent_parts (id, version_id, position, name, does) VALUES (1, 2, 1, 'n', 'd');
INSERT INTO proposal_intent_files (part_id, version_id, position, path) VALUES (1, 2, 1, 'a.rs');
INSERT INTO proposal_intent_entries (version_id, section, position, text) VALUES (2, 'decisions', 1, 'e');
INSERT INTO folder_stashes (id, number, base_tree_hash, tree_hash, revision_id, actor, state, created_at) VALUES (1, 1, 'b1', 't1', 1, 'human:ana', 'stashed', 0);
INSERT INTO folder_stash_drops (stash_id, actor, created_at) VALUES (1, 'human:ana', 0);
INSERT INTO task_plans (id, name, author_human, summary, approval, approved_at, state, created_at, updated_at, published_at) VALUES (1, 'plan', 'ana', 's', 'ok', 0, 'published', 0, 0, 0);
INSERT INTO task_plan_tasks (plan_id, task_number, key, created_at) VALUES (1, 2, 'two', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind) VALUES (3, 3, 'three', 'ana', 0, 0, 'human');
INSERT INTO completions (task_id, kind, created_at) VALUES (3, 'human', 0);
INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at) VALUES (3, (SELECT id FROM completions WHERE task_id = 3), 'ana', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, feature) VALUES (4, 4, 'four', 'ana', 0, 0, 1);
INSERT INTO flow_test_captures(id,revision_id,completion_id,captured_at,task_id,human) VALUES(1,1,(SELECT MAX(id) FROM completions),0,4,'ana');
INSERT INTO flow_test_origins(origin,capture_id) VALUES('abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG',1);
INSERT INTO flow_tests(task_id,passed,evidence,recorded_by_human,created_at,origin) VALUES(4,1,'the flow works','ana',0,'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG');
INSERT INTO flow_test_notices(task_id,completion_id) VALUES(4,(SELECT MAX(id) FROM completions));
INSERT INTO goals (id, number, owner, created_at) VALUES (1, 1, 'human:ana', 0);
INSERT INTO milestones (number, goal_id, key, created_at) VALUES (1, 1, 'start', 0), (2, 1, 'finish', 0);
INSERT INTO goal_boundaries (goal_id, version, section, position, text) VALUES (1, 1, 'constraint', 1, 'offline');
INSERT INTO goal_criteria (goal_id, version, key, position, required, proof, expect, target) VALUES (1, 1, 'C1', 1, 1, 'human', 'works', '');
INSERT INTO milestone_versions (goal_id, version, key, position, outcome) VALUES (1, 1, 'start', 1, 'start'), (1, 1, 'finish', 2, 'finish');
INSERT INTO milestone_criteria (goal_id, version, milestone_key, position, criterion_key) VALUES (1, 1, 'finish', 1, 'C1');
INSERT INTO milestone_needs (goal_id, version, milestone_key, position, needs_key) VALUES (1, 1, 'finish', 1, 'start');
INSERT INTO goal_delegations VALUES (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1, 1, 0, 0, 1, 0, 5, 3, 2, NULL, NULL);
INSERT INTO goal_delegation_areas VALUES (1, 1, 'backend');
INSERT INTO goal_delegation_kinds VALUES (1, 1, 'proposal');
INSERT INTO goal_delegation_models VALUES (1, 1, 'opus');
INSERT INTO goal_delegation_review_areas VALUES (1, 1, 'backend');
INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key) VALUES (1, 1, 'works offline', '', 'human:ana', 0, 'first');
INSERT INTO goal_submissions VALUES (1, 1, 'main', 0);
INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 0, NULL);
INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, created_at) VALUES (1, 'pause', 1, 'human:ana', 'wait', 'pause-1', 0);
INSERT INTO goal_review_receipts VALUES ('main', 'submit', 1, 1, NULL, 0), ('human:ana', 'approve', 1, 1, 'approve', 0);
INSERT INTO goal_delegation_grants (goal_id, version, digest, granted_by, created_at) VALUES (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'human:ana', 0);
INSERT INTO goal_delegation_revocations VALUES (1, 1, 'human:ana', 'stop', 0);
INSERT INTO plan_candidates(name,version,summary,author,created_at,command,review_all,request_key) VALUES ('sample',1,'s','frontend',0,'[{\"key\":\"one\"}]',0,'sample');
INSERT INTO plan_candidate_tasks(name,version,position,key,task_number) VALUES ('sample',1,1,'one',1);
INSERT INTO plan_decisions(name,version,action,actor,created_at) VALUES ('sample',1,'approve_and_publish','human:ana',0);
INSERT INTO plan_operations(name,version,position,op,task_number,needs_number) VALUES ('fix',1,1,'order',1,2);
INSERT INTO plan_candidate_criteria VALUES ('fix',1,'C1');
INSERT INTO plan_candidate_exposure VALUES ('fix',1,'provider','openai-codex');
INSERT INTO plan_candidate_spend VALUES ('fix',1,5);
INSERT INTO plan_candidates(name,version,summary,author,created_at,goal_id,goal_version,milestone_key,expected_plan_revision,command,review_all,request_key,kind,reason) VALUES ('fix',1,'s','main',0,1,1,'start',0,'[]',0,'fix','amendment','reorder');
INSERT INTO plan_operations(name,version,position,op,task_number) VALUES ('take',1,1,'adopt',1);
INSERT INTO plan_candidates(name,version,summary,author,created_at,goal_id,goal_version,milestone_key,expected_plan_revision,command,review_all,request_key,kind,reason) VALUES ('take',1,'s','human:ana',0,1,1,'start',0,'[]',0,'take','adoption','adopt');
INSERT INTO milestone_adoptions(name,version,position,task_number) VALUES ('take',1,1,1);
INSERT INTO plan_decisions(name,version,action,actor,created_at,milestone_number,expected_plan_revision) VALUES ('take',1,'approve_and_publish','human:ana',0,1,0);
INSERT INTO milestone_task_moves(task_number,kind,milestone_number,goal_version,from_milestone_number,plan_revision,actor,reason,request_key,created_at) VALUES (1,'transfer',2,1,1,0,'human:ana','belongs to finish','move-1',0);
INSERT INTO goal_verification_notices VALUES (1,1,'C1','scope',0);
INSERT INTO criterion_evidence(goal_id,version,criterion_key,number,actor,created_at,passed,revision_number,note,scope,request_key) VALUES (1,1,'C1',1,'human:ana',0,1,1,'verified','scope','proof');
INSERT INTO milestone_verifications VALUES (1,1,'finish','scope',0);
INSERT INTO goal_outcome_proof VALUES (1,1,'C1',1);
INSERT INTO goal_outcomes VALUES (1,1,1,0);
INSERT INTO agent_tags (agent_id,tag,created_at) VALUES (1,'main',0);
INSERT INTO messages (id,number,thread_id,sender_kind,sender_human,body,created_at) VALUES (13,13,13,'human','ana','hello',0);
INSERT INTO message_recipients (message_id,worker_id,addressed_as) VALUES (13,1,'agent');
INSERT INTO main_conversations (human,submission_id,message_number) VALUES ('ana','send-1',13);
INSERT INTO verification_obligations VALUES (1,1,'C1','human','','proof_due',NULL,0);
INSERT INTO goal_wakes VALUES (1,1,'needs_plan:MS-1',1,0);
INSERT INTO goals (id, number, owner, created_at) VALUES (2, 2, 'human:ana', 0);
INSERT INTO goal_delegations VALUES (2, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 2, 1, 1, 0, 0, 1, 0, 5, 3, 2, NULL, 100);
INSERT INTO goal_delegation_providers VALUES (2, 1, 'openai-codex');
INSERT INTO goal_delegation_payers VALUES (2, 1, 'work');
INSERT INTO goal_delegation_resources VALUES (2, 1, 'bucket');
INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key) VALUES (2, 1, 'bounded', '', 'human:ana', 0, 'second');
INSERT INTO team_modes (mode,set_by,created_at) VALUES ('compact','human:ana',0);
INSERT INTO knowledge_entries (id,number,kind,title,body,scope,revision_id,task_id,recorded_by,created_at) VALUES (1,1,'observation','t','b','project',1,1,'frontend',0),(2,2,'observation','t2','b2','project',1,1,'frontend',0);
INSERT INTO knowledge_decisions (entry_id,action,superseded_by_id,decided_by,created_at) VALUES (1,'supersede',2,'frontend',0);
INSERT INTO knowledge_switches (enabled,set_by,created_at) VALUES (1,'human:ana',0);
";

const APPEND_ONLY: [&str; 81] = [
    "milestone_adoptions",
    "milestone_task_moves",
    "goal_delegation_providers",
    "goal_delegation_payers",
    "goal_delegation_resources",
    "plan_candidate_exposure",
    "plan_candidate_spend",
    "verification_obligations",
    "goal_wakes",
    "knowledge_switches",
    "team_modes",
    "knowledge_entries",
    "knowledge_decisions",
    "goal_controls",
    "goal_delegations",
    "goal_delegation_areas",
    "goal_delegation_kinds",
    "goal_delegation_models",
    "goal_delegation_review_areas",
    "goal_delegation_grants",
    "goal_delegation_revocations",
    "plan_operations",
    "plan_candidate_criteria",
    "worker_session_routes",
    "goal_verification_notices",
    "flow_test_captures",
    "flow_test_origins",
    "flow_test_notices",
    "criterion_evidence",
    "milestone_verifications",
    "goal_outcome_proof",
    "goal_outcomes",
    "main_conversations",
    "goal_submissions",
    "goal_decisions",
    "goal_review_receipts",
    "plan_candidates",
    "plan_candidate_tasks",
    "plan_decisions",
    "completions",
    "revisions",
    "changesets",
    "proposal_versions",
    "reviews",
    "review_comments",
    "integrations",
    "messages",
    "events",
    "review_batch_lines",
    "review_batch_comments",
    "handoffs",
    "worker_permission_questions",
    "worker_permission_answers",
    "worker_permission_closures",
    "worker_question_messages",
    "message_choices",
    "review_again_requests",
    "message_ask_closures",
    "message_ask_notices",
    "message_ask_reopens",
    "message_line_refs",
    "worker_turns",
    "request_code_refs",
    "proposal_intent_parts",
    "proposal_intent_files",
    "proposal_intent_entries",
    "message_questions",
    "message_question_choices",
    "message_answers",
    "folder_stash_drops",
    "task_plan_tasks",
    "task_reopens",
    "flow_tests",
    "goals",
    "milestones",
    "goal_versions",
    "goal_boundaries",
    "goal_criteria",
    "milestone_versions",
    "milestone_criteria",
    "milestone_needs",
];

/// The append-only tables whose rows are derived in the transaction of a row that carries the time, so they have no `created_at` of their own.
const WITHOUT_CREATED_AT: [&str; 36] = [
    "milestone_adoptions",
    "goal_delegation_providers",
    "goal_delegation_payers",
    "goal_delegation_resources",
    "plan_candidate_exposure",
    "plan_candidate_spend",
    "goal_delegations",
    "goal_delegation_areas",
    "goal_delegation_kinds",
    "goal_delegation_models",
    "goal_delegation_review_areas",
    "plan_operations",
    "plan_candidate_criteria",
    "worker_session_routes",
    "flow_test_captures",
    "flow_test_origins",
    "flow_test_notices",
    "goal_outcome_proof",
    "main_conversations",
    "plan_candidate_tasks",
    "review_batch_lines",
    "worker_question_messages",
    "message_choices",
    "message_line_refs",
    "request_code_refs",
    "proposal_intent_parts",
    "proposal_intent_files",
    "proposal_intent_entries",
    "message_questions",
    "message_question_choices",
    "message_answers",
    "goal_boundaries",
    "goal_criteria",
    "milestone_versions",
    "milestone_criteria",
    "milestone_needs",
];

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    store
        .write(async |tx| {
            sqlx::raw_sql(SEED).execute(tx.conn()).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    (dir, store)
}

#[cfg(test)]
async fn refused(store: &Store, sql: &str) -> StoreError {
    exec(store, sql).await.unwrap_err()
}

#[tokio::test]
async fn baseline_creates_every_table_of_the_data_model() {
    let (_dir, _paths, store) = open().await;
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> '_sqlx_migrations'",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    let expected: BTreeSet<&str> = [
        "account_selections",
        "agent_changes",
        "agent_tags",
        "agents",
        "area_deny_commands",
        "area_mcp_servers",
        "areas",
        "changesets",
        "check_results",
        "check_run_members",
        "check_runs",
        "checklist_items",
        "checklists",
        "checkout",
        "checkpoints",
        "claims",
        "completions",
        "counters",
        "criterion_evidence",
        "dependencies",
        "events",
        "experiment_arms",
        "experiments",
        "failed_cleanups",
        "folder_runs_due",
        "folder_stash_conflicts",
        "folder_stash_drops",
        "flow_test_captures",
        "flow_test_notices",
        "flow_test_origins",
        "flow_tests",
        "folder_stashes",
        "folder_unstash_conflicts",
        "folder_unstashes",
        "git_sync",
        "goal_boundaries",
        "goal_controls",
        "goal_criteria",
        "goal_decisions",
        "goal_delegation_areas",
        "goal_delegation_grants",
        "goal_delegation_kinds",
        "goal_delegation_models",
        "goal_delegation_payers",
        "goal_delegation_providers",
        "goal_delegation_resources",
        "goal_delegation_review_areas",
        "goal_delegation_revocations",
        "goal_delegations",
        "goal_outcome_proof",
        "goal_outcomes",
        "goal_review_receipts",
        "goal_submissions",
        "goal_verification_notices",
        "goal_versions",
        "goal_wakes",
        "goals",
        "handoffs",
        "human_change_conflicts",
        "human_changes",
        "integration_requests",
        "integrations",
        "knowledge_decisions",
        "knowledge_entries",
        "knowledge_switches",
        "labels",
        "main_conversations",
        "main_copy_counters",
        "message_answers",
        "message_ask_closures",
        "message_ask_notices",
        "message_ask_reopens",
        "message_choices",
        "message_line_refs",
        "message_question_choices",
        "message_question_headers",
        "message_questions",
        "message_recipients",
        "messages",
        "milestone_adoptions",
        "milestone_task_moves",
        "milestone_criteria",
        "milestone_needs",
        "milestone_verifications",
        "milestone_versions",
        "milestones",
        "notify_needs_you",
        "notify_outbox",
        "notify_sends",
        "notify_state",
        "pending_review_fixes",
        "plan_candidate_criteria",
        "plan_candidate_exposure",
        "plan_candidate_spend",
        "plan_candidate_tasks",
        "plan_candidates",
        "plan_decisions",
        "plan_operations",
        "project_pause",
        "proposal_intent_entries",
        "proposal_intent_files",
        "proposal_intent_parts",
        "proposal_versions",
        "proposals",
        "refs",
        "refused_logins",
        "remote_states",
        "request_attachments",
        "request_code_refs",
        "request_comments",
        "request_draft_card_needs",
        "request_draft_cards",
        "request_draft_edges",
        "request_drafts",
        "requests",
        "review_batch_comments",
        "review_batch_integrations",
        "review_batch_lines",
        "review_batch_marks",
        "review_batch_members",
        "review_batch_requests",
        "review_batch_waits",
        "review_again_requests",
        "review_batches",
        "review_comments",
        "review_plan_members",
        "review_plans",
        "review_scope_choices",
        "review_scopes",
        "reviews",
        "revision_commits",
        "revisions",
        "sessions",
        "setup_preflights",
        "shared_changes",
        "task_expected_paths",
        "task_labels",
        "task_plan_draft_checklist_items",
        "task_plan_draft_labels",
        "task_plan_draft_needs",
        "task_plan_draft_tasks",
        "task_plan_tasks",
        "task_plans",
        "task_reopens",
        "task_reports",
        "tasks",
        "team_modes",
        "tool_schema_hashes",
        "verification_obligations",
        "worker_cursors",
        "worker_park_waits",
        "worker_permission_answers",
        "worker_permission_closures",
        "worker_permission_questions",
        "worker_previous_sessions",
        "worker_processes",
        "worker_proposals",
        "worker_question_messages",
        "worker_runtime_moves",
        "worker_session_routes",
        "worker_start_queue",
        "worker_start_queue_proposals",
        "worker_start_queue_tasks",
        "worker_tasks",
        "worker_turn_helper_models",
        "worker_turn_models",
        "worker_turns",
        "workers",
        "workspace_conflicts",
        "workspaces",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        found.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        expected
    );
}

#[tokio::test]
async fn append_only_tables_have_both_triggers() {
    let (_dir, store) = seeded().await;
    for table in APPEND_ONLY {
        for operation in ["update", "delete"] {
            let name = format!("{table}_no_{operation}");
            let triggers = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?1 AND tbl_name = ?2",
            )
            .bind(&name)
            .bind(table)
            .fetch_one(store.read())
            .await
            .unwrap();
            assert_eq!(triggers, 1, "{name}");
        }
        let created_at = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = 'created_at'",
        )
        .bind(table)
        .fetch_one(store.read())
        .await
        .unwrap();
        let expected_created_at = i64::from(!WITHOUT_CREATED_AT.contains(&table));
        assert_eq!(created_at, expected_created_at, "{table}.created_at");

        let expected = format!("{table} is append-only");
        let update = refused(&store, &format!("UPDATE {table} SET rowid = rowid")).await;
        assert!(update.to_string().contains(&expected), "{update}");
        let delete = refused(&store, &format!("DELETE FROM {table}")).await;
        assert!(delete.to_string().contains(&expected), "{delete}");
        assert!(count(&store, &format!("SELECT COUNT(*) FROM {table}")).await >= 1);
    }
}

#[tokio::test]
async fn one_unreleased_implementation_claim_per_task() {
    let (_dir, store) = seeded().await;
    let claim = "INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at) VALUES ('implementation', 2, 1, 0, 0)";
    exec(&store, claim).await.unwrap();
    let error = refused(&store, claim).await;
    assert!(error.unique_violation());
    assert_eq!(error.constraint().as_deref(), Some("claims.task_id"));
    exec(
        &store,
        "UPDATE claims SET released_at = 1, release_reason = 'done' WHERE task_id = 2",
    )
    .await
    .unwrap();
    exec(&store, claim).await.unwrap();
    // Review claims on the same table do not collide with the task index.
    exec(
        &store,
        "INSERT INTO claims (kind, proposal_id, worker_id, acquired_at, renewed_at) VALUES ('review', 1, 1, 0, 0)",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn one_unreleased_review_claim_per_proposal() {
    let (_dir, store) = seeded().await;
    let claim = "INSERT INTO claims (kind, proposal_id, worker_id, acquired_at, renewed_at) VALUES ('review', 1, 1, 0, 0)";
    exec(&store, claim).await.unwrap();
    let error = refused(&store, claim).await;
    assert!(error.unique_violation());
    assert_eq!(error.constraint().as_deref(), Some("claims.proposal_id"));
    exec(
        &store,
        "UPDATE claims SET released_at = 1 WHERE proposal_id = 1",
    )
    .await
    .unwrap();
    exec(&store, claim).await.unwrap();
}

#[tokio::test]
async fn a_claim_needs_the_target_its_kind_names() {
    let (_dir, store) = seeded().await;
    for sql in [
        "INSERT INTO claims (kind, worker_id, acquired_at, renewed_at) VALUES ('implementation', 1, 0, 0)",
        "INSERT INTO claims (kind, task_id, proposal_id, worker_id, acquired_at, renewed_at) VALUES ('implementation', 2, 1, 1, 0, 0)",
        "INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at) VALUES ('review', 2, 1, 0, 0)",
    ] {
        let error = refused(&store, sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("claims_target_matches_kind"),
            "{sql}"
        );
    }
}

#[tokio::test]
async fn one_active_task_workspace_per_task() {
    let (_dir, store) = seeded().await;
    let again = |state: &str, kind: &str, number: u32| {
        format!(
            "INSERT INTO workspaces (number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES ({number}, 1, 1, '{kind}', 'ws/x{number}', 1, '{state}', 0)"
        )
    };
    let error = refused(&store, &again("active", "task", 2)).await;
    assert_eq!(error.constraint().as_deref(), Some("workspaces.task_id"));
    let missing = refused(&store, &again("missing", "task", 2)).await;
    assert!(missing.unique_violation());
    exec(&store, &again("archived", "task", 3)).await.unwrap();
    exec(&store, &again("active", "review", 4)).await.unwrap();
    exec(
        &store,
        "UPDATE workspaces SET state = 'abandoned' WHERE id = 1",
    )
    .await
    .unwrap();
    exec(&store, &again("active", "task", 5)).await.unwrap();
    let ownerless = "INSERT INTO workspaces (number, task_id, kind, path, base_revision_id, state, created_at) VALUES (6, 2, 'task', 'ws/sync', 1, 'active', 0)";
    exec(&store, ownerless).await.unwrap();
}

#[tokio::test]
async fn one_open_proposal_per_task() {
    let (_dir, store) = seeded().await;
    let proposal = |number: u32, state: &str| {
        let reason = if state == "closed" {
            "'replaced'"
        } else {
            "NULL"
        };
        format!(
            "INSERT INTO proposals (number, task_id, author_worker_id, title, state, close_reason, created_at, updated_at) VALUES ({number}, 1, 1, 'p', '{state}', {reason}, 0, 0)"
        )
    };
    let error = refused(&store, &proposal(2, "open")).await;
    assert_eq!(error.constraint().as_deref(), Some("proposals.task_id"));
    exec(&store, &proposal(2, "closed")).await.unwrap();
    exec(&store, &proposal(3, "integrated")).await.unwrap();
    exec(
        &store,
        "UPDATE proposals SET state = 'closed', close_reason = 'replaced' WHERE id = 1",
    )
    .await
    .unwrap();
    exec(&store, &proposal(4, "open")).await.unwrap();
}

#[tokio::test]
async fn proposal_versions_are_unique_per_proposal() {
    let (_dir, store) = seeded().await;
    let version = |n: u32| {
        format!(
            "INSERT INTO proposal_versions (proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, {n}, 1, 't', 1, 'frontend', 0)"
        )
    };
    let error = refused(&store, &version(1)).await;
    assert!(error.unique_violation());
    exec(&store, &version(2)).await.unwrap();
    let zero = refused(&store, &version(0)).await;
    assert_eq!(
        zero.constraint().as_deref(),
        Some("proposal_versions_version_positive")
    );
}

#[tokio::test]
async fn dependency_self_edge_is_refused() {
    let (_dir, store) = seeded().await;
    let error = refused(
        &store,
        "INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (1, 1, 'direct', 'x', 0)",
    )
    .await;
    assert_eq!(
        error.constraint().as_deref(),
        Some("dependencies_no_self_edge")
    );
    exec(
        &store,
        "INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (1, 2, 'direct', 'x', 0)",
    )
    .await
    .unwrap();
    let origin = refused(
        &store,
        "INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (2, 1, 'other', 'x', 0)",
    )
    .await;
    assert_eq!(
        origin.constraint().as_deref(),
        Some("dependencies_origin_values")
    );
}

#[tokio::test]
async fn review_needs_exactly_one_reviewer() {
    let (_dir, store) = seeded().await;
    let review = |worker: &str, human: &str| {
        format!(
            "INSERT INTO reviews (version_id, reviewer_worker_id, reviewer_human, verdict, body, created_at) VALUES (1, {worker}, {human}, 'approve', 'b', 0)"
        )
    };
    for sql in [review("NULL", "NULL"), review("1", "'human:ana'")] {
        let error = refused(&store, &sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("reviews_exactly_one_reviewer")
        );
    }
    exec(&store, &review("NULL", "'human:ana'")).await.unwrap();
    exec(&store, &review("1", "NULL")).await.unwrap();
}

#[tokio::test]
async fn message_recipient_needs_exactly_one_target() {
    let (_dir, store) = seeded().await;
    let recipient = |worker: &str, human: &str| {
        format!(
            "INSERT INTO message_recipients (message_id, worker_id, human, addressed_as) VALUES (1, {worker}, {human}, 'agent')"
        )
    };
    for sql in [recipient("NULL", "NULL"), recipient("1", "'human:ana'")] {
        let error = refused(&store, &sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("message_recipients_exactly_one_target")
        );
    }
    exec(&store, &recipient("1", "NULL")).await.unwrap();
    let duplicate = refused(&store, &recipient("1", "NULL")).await;
    assert!(duplicate.unique_violation());
    exec(&store, &recipient("NULL", "'human:ana'"))
        .await
        .unwrap();
    let duplicate = refused(&store, &recipient("NULL", "'human:ana'")).await;
    assert!(duplicate.unique_violation());
}

#[tokio::test]
async fn message_sender_matches_its_kind() {
    let (_dir, store) = seeded().await;
    let message = |number: u32, kind: &str, worker: &str, human: &str| {
        format!(
            "INSERT INTO messages (number, thread_id, sender_kind, sender_worker_id, sender_human, body, created_at) VALUES ({number}, 1, '{kind}', {worker}, {human}, 'b', 0)"
        )
    };
    for sql in [
        message(2, "worker", "NULL", "NULL"),
        message(2, "human", "1", "NULL"),
        message(2, "fold", "1", "NULL"),
        message(2, "fold", "NULL", "'human:ana'"),
    ] {
        let error = refused(&store, &sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("messages_sender_matches_kind"),
            "{sql}"
        );
    }
    exec(&store, &message(2, "worker", "1", "NULL"))
        .await
        .unwrap();
    exec(&store, &message(3, "human", "NULL", "'human:ana'"))
        .await
        .unwrap();
    let orphan = refused(
        &store,
        "INSERT INTO messages (number, thread_id, sender_kind, body, created_at) VALUES (4, 99, 'fold', 'b', 0)",
    )
    .await;
    assert_eq!(orphan.constraint(), None);
}

#[tokio::test]
async fn comment_range_check_refuses_start_after_end() {
    let (_dir, store) = seeded().await;
    let comment = |number: u32, start: &str, end: &str, worker: &str, human: &str| {
        format!(
            "INSERT INTO review_comments (number, version_id, review_id, author_worker_id, author_human, path, start_line, end_line, side, body, created_at) VALUES ({number}, 1, 1, {worker}, {human}, 'a.rs', {start}, {end}, 'new', 'b', 0)"
        )
    };
    let backwards = refused(&store, &comment(2, "9", "3", "1", "NULL")).await;
    assert_eq!(
        backwards.constraint().as_deref(),
        Some("review_comments_range_order")
    );
    let zero = refused(&store, &comment(2, "0", "3", "1", "NULL")).await;
    assert_eq!(
        zero.constraint().as_deref(),
        Some("review_comments_range_order")
    );
    let half = refused(&store, &comment(2, "3", "NULL", "1", "NULL")).await;
    assert_eq!(
        half.constraint().as_deref(),
        Some("review_comments_lines_both_or_neither")
    );
    let authors = refused(&store, &comment(2, "1", "2", "1", "'human:ana'")).await;
    assert_eq!(
        authors.constraint().as_deref(),
        Some("review_comments_exactly_one_author")
    );
    exec(&store, &comment(2, "3", "3", "1", "NULL"))
        .await
        .unwrap();
    exec(&store, &comment(3, "3", "9", "NULL", "'human:ana'"))
        .await
        .unwrap();
    exec(
        &store,
        "INSERT INTO review_comments (number, version_id, review_id, author_worker_id, body, created_at, reply_to) VALUES (4, 1, 1, 1, 'whole version', 0, 2)",
    )
    .await
    .unwrap();
    let side = refused(
        &store,
        "INSERT INTO review_comments (number, version_id, review_id, author_worker_id, side, body, created_at) VALUES (5, 1, 1, 1, 'middle', 'b', 0)",
    )
    .await;
    assert_eq!(
        side.constraint().as_deref(),
        Some("review_comments_side_values")
    );
}

#[tokio::test]
async fn integration_columns_match_their_kind() {
    let (_dir, store) = seeded().await;
    let integration = |kind: &str, proposal: &str, version: &str, remote: &str| {
        format!(
            "INSERT INTO integrations (number, kind, proposal_id, version_id, remote_commit, result, actor, created_at) VALUES ((SELECT MAX(number) + 1 FROM integrations), '{kind}', {proposal}, {version}, {remote}, 'refused', 'fold', 0)"
        )
    };
    for sql in [
        integration("proposal", "1", "NULL", "NULL"),
        integration("proposal", "NULL", "1", "NULL"),
        integration("pull", "1", "NULL", "'abc'"),
        integration("pull", "NULL", "NULL", "NULL"),
        integration("pull", "NULL", "1", "'abc'"),
    ] {
        let error = refused(&store, &sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("integrations_columns_match_kind"),
            "{sql}"
        );
    }
    exec(&store, &integration("proposal", "1", "1", "'abc'"))
        .await
        .unwrap();
    exec(&store, &integration("proposal", "1", "1", "NULL"))
        .await
        .unwrap();
    exec(&store, &integration("pull", "NULL", "NULL", "'abc'"))
        .await
        .unwrap();
}

#[tokio::test]
async fn completion_integration_matches_its_kind() {
    let (_dir, store) = seeded().await;
    for sql in [
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (2, 'integration', NULL, 0)",
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (2, 'children', 1, 0)",
    ] {
        let error = refused(&store, sql).await;
        assert_eq!(
            error.constraint().as_deref(),
            Some("completions_integration_matches_kind")
        );
    }
    exec(
        &store,
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (2, 'children', NULL, 0)",
    )
    .await
    .unwrap();
    let again = refused(
        &store,
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (2, 'children', NULL, 0)",
    )
    .await;
    assert!(
        again.to_string().contains("completions_task_open"),
        "{again}"
    );
}

#[tokio::test]
async fn import_source_is_only_on_the_first_revision() {
    let (_dir, store) = seeded().await;
    let revision = |number: u32, source: &str| {
        format!(
            "INSERT INTO revisions (number, hash, tree_hash, parent_id, import_source, created_at) VALUES ({number}, 'h{number}', 't', 1, {source}, 0)"
        )
    };
    let error = refused(&store, &revision(2, "'/src/app'")).await;
    assert_eq!(
        error.constraint().as_deref(),
        Some("revisions_import_source_first_only")
    );
    exec(&store, &revision(2, "NULL")).await.unwrap();
    let duplicate_hash = refused(
        &store,
        "INSERT INTO revisions (number, hash, tree_hash, parent_id, created_at) VALUES (3, 'h2', 't', 1, 0)",
    )
    .await;
    assert_eq!(
        duplicate_hash.constraint().as_deref(),
        Some("revisions.hash")
    );
    let (_dir, _paths, fresh) = open().await;
    exec(
        &fresh,
        "INSERT INTO revisions (number, hash, tree_hash, import_source, created_at) VALUES (1, 'h1', 't', '/src/app', 0)",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn events_keep_rows_when_their_task_is_deleted() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO events (type, actor, task_id, proposal_id, workspace_id, revision_id, data, created_at) VALUES ('task.created', 'fold', 12, 3, 4, 5, '{}', 0)",
    )
    .await
    .unwrap();
    exec(&store, "INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (1, 2, 'direct', 'x', 0)")
        .await
        .unwrap();
    exec(&store, "DELETE FROM tasks WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(count(&store, "SELECT COUNT(*) FROM dependencies").await, 0);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM events WHERE task_id = 12").await,
        1
    );
    // A message is never deleted, so `message_id` is the one reference column with a foreign key.
    let foreign_keys: Vec<(String, String)> = sqlx::query_as(
        "SELECT f.\"from\", f.\"table\" FROM sqlite_master m, pragma_foreign_key_list(m.name) f WHERE m.name = 'events'",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(
        foreign_keys,
        [("message_id".to_owned(), "messages".to_owned())]
    );
    let bad_data = refused(
        &store,
        "INSERT INTO events (type, actor, data, created_at) VALUES ('task.created', 'fold', '[1]', 0)",
    )
    .await;
    assert_eq!(
        bad_data.constraint().as_deref(),
        Some("events_data_is_object")
    );
}

#[tokio::test]
async fn other_foreign_keys_are_enforced() {
    let (_dir, store) = seeded().await;
    for sql in [
        "INSERT INTO workers (agent_id, name, created_at) VALUES (99, 'ghost', 0)",
        "INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (99, 'review', 0)",
        "INSERT INTO proposals (number, task_id, author_worker_id, title, created_at, updated_at) VALUES (9, 99, 1, 'p', 0, 0)",
        "INSERT INTO workspaces (number, task_id, kind, path, base_revision_id, state, created_at) VALUES (9, 2, 'task', 'p', 99, 'active', 0)",
        "INSERT INTO refs (name, revision_id) VALUES ('main', 99)",
        "INSERT INTO task_labels (task_id, label_id) VALUES (1, 99)",
        "DELETE FROM agents WHERE id = 1",
        "DELETE FROM revisions WHERE id = 1",
    ] {
        let error = refused(&store, sql).await;
        let message = error.to_string();
        assert!(
            message.contains("FOREIGN KEY") || message.contains("append-only"),
            "{sql}: {message}"
        );
    }
    exec(
        &store,
        "INSERT INTO refs (name, revision_id) VALUES ('main', 1)",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn status_and_flags_are_checked_columns() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "UPDATE tasks SET status = 'review', blocked = 1 WHERE id = 1",
    )
    .await
    .unwrap();
    for sql in [
        "UPDATE tasks SET blocked = 2 WHERE id = 1",
        "UPDATE tasks SET human_review = 2 WHERE id = 1",
        "UPDATE proposals SET state = 'merged' WHERE id = 1",
        "UPDATE workspaces SET state = 'gone' WHERE id = 1",
    ] {
        assert!(exec(&store, sql).await.is_err(), "{sql}");
    }
    let defaults = count(
        &store,
        "SELECT COUNT(*) FROM tasks WHERE id = 2 AND status = 'backlog' AND blocked = 0 AND human_review = 0",
    )
    .await;
    assert_eq!(defaults, 1);
}

#[tokio::test]
async fn label_links_go_with_their_task_or_their_label() {
    let (_dir, store) = seeded().await;
    for sql in [
        "INSERT INTO labels (id, name, color, created_at) VALUES (11, 'a', 'sage', 0), (12, 'b', 'teal', 0)",
        "INSERT INTO task_labels (task_id, label_id) VALUES (1, 11), (1, 12), (2, 11), (2, 12)",
        "DELETE FROM labels WHERE id = 11",
    ] {
        exec(&store, sql).await.unwrap();
    }
    assert_eq!(count(&store, "SELECT COUNT(*) FROM task_labels").await, 2);
    exec(&store, "DELETE FROM tasks WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM task_labels WHERE task_id = 1 AND label_id = 12"
        )
        .await,
        1
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM task_labels").await, 1);
}

#[tokio::test]
async fn task_titles_label_names_and_colours_are_checked() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO labels (name, color, created_at) VALUES ('a', 'sage', 0)",
    )
    .await
    .unwrap();
    for (sql, rule) in [
        (
            "INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES (9, '  ', 'x', 0, 0)",
            "tasks_title_single_line",
        ),
        (
            "UPDATE tasks SET title = 'a' || char(10) || 'b' WHERE id = 1",
            "tasks_title_single_line",
        ),
        (
            "UPDATE tasks SET title = 'a' || char(13) WHERE id = 1",
            "tasks_title_single_line",
        ),
        (
            "INSERT INTO labels (name, color, created_at) VALUES ('', 'sage', 0)",
            "labels_name_single_line",
        ),
        (
            "UPDATE labels SET name = 'x' || char(10) WHERE name = 'a'",
            "labels_name_single_line",
        ),
        (
            "INSERT INTO labels (name, color, created_at) VALUES ('b', 'green', 0)",
            "labels_color_values",
        ),
        (
            "UPDATE labels SET color = 'Sage' WHERE name = 'a'",
            "labels_color_values",
        ),
    ] {
        let message = refused(&store, sql).await.to_string();
        assert!(message.contains(rule), "{sql}: {message}");
    }
    for color in [
        "sage", "slate", "teal", "ink", "gold", "moss", "plum", "stone",
    ] {
        exec(
            &store,
            &format!("UPDATE labels SET color = '{color}' WHERE name = 'a'"),
        )
        .await
        .unwrap();
    }
    exec(&store, "UPDATE tasks SET title = 'renamed' WHERE id = 1")
        .await
        .unwrap();
}
