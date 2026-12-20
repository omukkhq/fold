-- A project as fold v0.12.0 leaves it after a few days of work, at its last schema (project migration 0110). Every row keeps the shape that v0.12.0's commands write, so the upgrade tests read the same history a real project brings: tasks in each column, nested and archived tasks, human tasks, claims, workspaces with checkpoints, proposals with versions and reviews, check runs, integrations and completions, a reopen, messages with answered and open asks, workers with turns and costs, and a published and a drafted plan.
INSERT INTO agents (id, name, created_at) VALUES
    (1, 'main', 1765800000000), (2, 'web-lead', 1765800060000), (3, 'builder', 1765800120000),
    (4, 'review-lead', 1765800180000), (5, 'reviewer', 1765800240000), (6, 'builder-2', 1765800300000);
INSERT INTO agent_tags (agent_id, tag, created_at, granted_by) VALUES
    (1, 'main', 1765800000000, 'human:dev'), (2, 'lead', 1765800060000, 'main');
INSERT INTO workers (id, agent_id, name, parent_worker_id, last_call_at, activity, created_at) VALUES
    (1, 1, 'main', NULL, 1765818000000, NULL, 1765800000000),
    (2, 2, 'web-lead', NULL, 1765817400000, 'planning the login work', 1765800060000),
    (3, 3, 'builder', NULL, 1765816800000, 'fixing the crash', 1765800120000),
    (4, 4, 'review-lead', NULL, 1765816200000, NULL, 1765800180000),
    (5, 5, 'reviewer', NULL, 1765815600000, 'reviewing #P-2', 1765800240000),
    (6, 6, 'builder-2', NULL, 1765815000000, NULL, 1765800300000),
    (7, 3, 'builder/tests', 3, 1765814400000, 'running the tests', 1765801200000);
-- Label 1 and area 1 are `main`, which the migrations make.
INSERT INTO labels (id, name, color, created_at) VALUES (2, 'web', 'sage', 1765800000000), (3, 'bug', 'plum', 1765800000000);
INSERT INTO areas (id, name, label_id, lead_agent_id, created_by, created_at, instructions, model, advisor) VALUES
    (2, 'web', 2, 2, 'main', 1765800060000, 'Keep the pages accessible.', 'sonnet', 'opus');
INSERT INTO git_sync (id, enabled_by, enabled_at) VALUES (1, 'human:dev', 1765800000000);
INSERT INTO project_pause (id, paused_at, paused_by, resumed_at) VALUES (1, NULL, NULL, 1765812000000);

INSERT INTO requests (id, number, kind, title, body, state, requester, drafter_worker_id, drafter_since, close_reason, created_at, updated_at, area_id, escalated_at) VALUES
    (1, 1, NULL, NULL, 'The login page should remember the user.', 'open', 'builder', NULL, NULL, NULL, 1765801800000, 1765801800000, 2, NULL),
    (2, 2, 'bug', 'Crash on empty password', 'The form crashes when the password is empty.', 'closed', 'human:dev', NULL, NULL, 'Became #T-4', 1765801860000, 1765802400000, 2, NULL);

-- T-1 Done by integration; T-2 In progress with a workspace; T-3 In review; T-4 In progress after changes were requested; T-5 a parent in Backlog; T-6 Todo without a proposal; T-7 In progress by claim; T-8 a parent Done by its children; T-9 its Done child; T-10 a human task in Backlog; T-11 a human task Done; T-12 archived; T-13 marked for human review and held; T-14 reopened; T-15 In progress and blocked; T-16 a feature parent that waits for its flow test; T-17 its Done child.
INSERT INTO tasks (id, number, title, description, created_by, created_at, updated_at, archived_at, human_review, human_reviewer, human_review_reason, human_review_set_by, status, blocked, remote_commit, request_id, kind, hold_reason, hold_set_by, hold_set_at, model, feature) VALUES
    (1, 1, 'Add the login form', 'A form with a name and a password.', 'web-lead', 1765800600000, 1765807200000, NULL, 0, NULL, NULL, NULL, 'done', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (2, 2, 'Add the login API', 'POST /login checks the password.', 'web-lead', 1765800600000, 1765807800000, NULL, 0, NULL, NULL, NULL, 'in_progress', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, 'opus', 0),
    (3, 3, 'Style the header', '', 'web-lead', 1765800660000, 1765808400000, NULL, 0, NULL, NULL, NULL, 'review', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (4, 4, 'Fix the crash on an empty password', 'From #RQ-2.', 'web-lead', 1765802460000, 1765809000000, NULL, 0, NULL, NULL, NULL, 'in_progress', 0, NULL, 2, 'proposal', NULL, NULL, NULL, NULL, 0),
    (5, 5, 'Login', 'The whole login flow.', 'main', 1765800540000, 1765807200000, NULL, 0, NULL, NULL, NULL, 'backlog', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (6, 6, 'Write the login docs', '', 'web-lead', 1765800720000, 1765800720000, NULL, 0, NULL, NULL, NULL, 'todo', 0, NULL, NULL, 'no_proposal', NULL, NULL, NULL, NULL, 0),
    (7, 7, 'Check the login logs', '', 'web-lead', 1765800720000, 1765809600000, NULL, 0, NULL, NULL, NULL, 'in_progress', 0, NULL, NULL, 'no_proposal', NULL, NULL, NULL, NULL, 0),
    (8, 8, 'Sign out', '', 'main', 1765800780000, 1765806600000, NULL, 0, NULL, NULL, NULL, 'done', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (9, 9, 'Add the sign-out button', '', 'web-lead', 1765800780000, 1765806600000, NULL, 0, NULL, NULL, NULL, 'done', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (10, 10, 'Approve the header copy', '', 'main', 1765800840000, 1765800840000, NULL, 0, NULL, NULL, NULL, 'backlog', 0, NULL, NULL, 'human', NULL, NULL, NULL, NULL, 0),
    (11, 11, 'Buy the domain', '', 'main', 1765800840000, 1765803600000, NULL, 0, NULL, NULL, NULL, 'done', 0, NULL, NULL, 'human', NULL, NULL, NULL, NULL, 0),
    (12, 12, 'Old spike', '', 'web-lead', 1765800900000, 1765804200000, 1765804200000, 0, NULL, NULL, NULL, 'todo', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (13, 13, 'Store the session token', '', 'web-lead', 1765800960000, 1765804800000, NULL, 1, 'dev', 'Security change.', 'main', 'todo', 0, NULL, NULL, 'proposal', 'Waits for the security review.', 'human:dev', 1765804800000, NULL, 0),
    (14, 14, 'Add the password rules', '', 'web-lead', 1765801020000, 1765811400000, NULL, 0, NULL, NULL, NULL, 'todo', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (15, 15, 'Show the crash message', '', 'web-lead', 1765801080000, 1765810200000, NULL, 0, NULL, NULL, NULL, 'in_progress', 1, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 0),
    (16, 16, 'Onboarding', '', 'main', 1765801140000, 1765810800000, NULL, 0, NULL, NULL, NULL, 'todo', 0, NULL, NULL, 'proposal', NULL, NULL, NULL, NULL, 1),
    (17, 17, 'Write the welcome text', '', 'web-lead', 1765801140000, 1765810500000, NULL, 0, NULL, NULL, NULL, 'done', 0, NULL, NULL, 'no_proposal', NULL, NULL, NULL, NULL, 0);
INSERT INTO task_labels (task_id, label_id) VALUES (1, 2), (2, 2), (3, 2), (4, 2), (4, 3), (15, 3);
INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES
    (2, 1, 'direct', 'web-lead', 1765800600000),
    (10, 3, 'direct', 'main', 1765800840000),
    (15, 4, 'direct', 'web-lead', 1765801080000),
    (5, 1, 'checklist', 'main', 1765801260000),
    (5, 6, 'checklist', 'main', 1765801260000),
    (8, 9, 'checklist', 'main', 1765801260000),
    (16, 17, 'checklist', 'main', 1765801260000);
INSERT INTO checklists (id, task_id, name, position, created_at) VALUES
    (1, 5, 'Parts', 1, 1765801260000), (2, 8, 'Parts', 1, 1765801260000), (3, 16, 'Parts', 1, 1765801260000), (4, 2, 'Steps', 1, 1765801320000);
INSERT INTO checklist_items (id, number, checklist_id, text, linked_task_id, position, done_at, done_by, created_at) VALUES
    (1, 1, 1, NULL, 1, 1, 1765807200000, 'fold', 1765801260000),
    (2, 2, 1, NULL, 6, 2, NULL, NULL, 1765801260000),
    (3, 3, 2, NULL, 9, 1, 1765806600000, 'fold', 1765801260000),
    (4, 4, 3, NULL, 17, 1, 1765810500000, 'fold', 1765801260000),
    (5, 5, 4, 'Hash the password', NULL, 1, 1765808100000, 'builder-2', 1765801320000),
    (6, 6, 4, 'Limit the attempts', NULL, 2, NULL, NULL, 1765801320000);

INSERT INTO worker_processes (id, agent_id, role, area_id, model, session_id, pid, state, started_by, started_at, stopped_at, idle_since, turns, cost_micro_usd, cache_read_tokens, cache_write_tokens, context_tokens, exit_code, failed_turns, session_cost_micro_usd, fold_fingerprint, requested_model) VALUES
    (1, 1, 'main', NULL, 'opus', 'sess-main', 4100, 'idle', 'human:dev', 1765800000000, NULL, 1765818000000, 12, 4200000, 900000, 120000, 64000, NULL, 0, 4200000, 'fp-0.12.0', NULL),
    (2, 2, 'area_lead', 2, 'sonnet', 'sess-lead', 4101, 'working', 'main', 1765800060000, NULL, NULL, 8, 1300000, 400000, 50000, 41000, NULL, 0, 1300000, 'fp-0.12.0', 'sonnet'),
    (3, 3, 'task_worker', 2, 'sonnet', 'sess-builder', 4102, 'idle', 'web-lead', 1765800120000, NULL, 1765816800000, 6, 2100000, 700000, 90000, 52000, NULL, 1, 2100000, 'fp-0.12.0', 'sonnet'),
    (4, 4, 'review_lead', NULL, 'sonnet', 'sess-review-lead', 4103, 'idle', 'main', 1765800180000, NULL, 1765816200000, 3, 300000, 100000, 20000, 18000, NULL, 0, 300000, 'fp-0.12.0', NULL),
    (5, 5, 'reviewer', NULL, 'opus', 'sess-reviewer', 4104, 'working', 'review-lead', 1765800240000, NULL, NULL, 4, 1600000, 500000, 60000, 47000, NULL, 0, 1600000, 'fp-0.12.0', 'opus'),
    (6, 6, 'task_worker', 2, 'opus', 'sess-builder-2b', NULL, 'stopped', 'web-lead', 1765800300000, 1765815000000, NULL, 5, 2500000, 800000, 100000, 60000, 0, 0, 900000, 'fp-0.12.0', 'opus');
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (3, 4), (3, 7), (3, 15), (6, 2);
INSERT INTO worker_previous_sessions (id, worker_process_id, session_id, reason, ended_at) VALUES
    (1, 6, 'sess-builder-2a', 'handoff', 1765812000000);
INSERT INTO sessions (id, agent_id, pid, started_at, ended_at, last_call_at, cwd) VALUES
    (1, 1, 4100, 1765800000000, NULL, 1765818000000, '/home/dev/shop'),
    (2, 3, 4102, 1765800120000, NULL, 1765816800000, '/home/dev/shop/.fold/workers/builder/start'),
    (3, 6, 4090, 1765800300000, 1765815000000, 1765814940000, '/home/dev/shop/.fold/workers/builder-2/start'),
    (4, NULL, 4200, 1765806000000, 1765806060000, NULL, NULL);

INSERT INTO revisions (id, number, hash, tree_hash, parent_id, integration_id, import_source, created_at) VALUES
    (1, 1, '82f3e9c695dc6b8d1b11818d5701919e286de8d47f7c3eb3100c485f79e57828', 'd65b9362e438549d1cf747e387a5958e443300e4aa71f741879ae9e2f0b2680d', NULL, NULL, 'git:cc963652d2552da3cf207aa09c6027f381ede298640479512e2c8fe4c8b31a93', 1765800000000),
    (2, 2, 'db77fd01af957221a4989b64b3770a83a3c56068405b9f0e9408feae57fd17e4', '10dbc4a0cc31607ed85172696a121934c30f861f705ff4392ae6f58b0dac2b2f', 1, 1, NULL, 1765806600000),
    (3, 3, 'e49d63b2a8a78f048bafc4b4590029603a5a4165ee8bf98af15d62f24cd83479', '0d9de3abb1b9f7b623987f263238712d7f97c4ded4a65a65d9bd5d7197dd0b27', 2, 2, NULL, 1765807200000),
    (4, 4, 'a2ec8adac7fd24b4b7a8edd89d06990579f6123f5724a14b47ee4bddfb2ba572', '9c58d1784688e8ef23021fce0fa248147251ff6cff1ed974dd1bcaf54d31736f', 3, 3, NULL, 1765807500000),
    (5, 5, '5eb242aeb68552862913d602cff36deb4cafc18a46cfdea393b4bc1c6917a669', '21d35fb6f43c5ae580d04ea7a7ab2e07c7d0667b83ec1d25349a388a8789a1a8', 4, 4, NULL, 1765811100000);
INSERT INTO refs (name, revision_id) VALUES ('main', 5);
INSERT INTO revision_commits (revision_id, branch, "commit", created_at) SELECT id, 'main', substr(hash, 1, 40), created_at FROM revisions;

INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, proposal_id, state, changed_files, last_activity_at, created_at, closed_at, sync_checkpoint_id, version_id, review_batch_id, directory_removed_at, removal_started_at) VALUES
    (1, 1, 1, 3, 'task', '.fold/ws/t-1', 1, NULL, 'archived', 0, 1765806300000, 1765801500000, 1765807200000, NULL, NULL, NULL, 1765807260000, 1765807260000),
    (2, 2, 2, 6, 'task', '.fold/ws/t-2', 3, NULL, 'active', 3, 1765814400000, 1765807560000, NULL, NULL, NULL, NULL, NULL, NULL),
    (3, 3, 3, 3, 'task', '.fold/ws/t-3', 3, NULL, 'active', 1, 1765808280000, 1765807620000, NULL, NULL, NULL, NULL, NULL, NULL),
    (4, 4, 4, 3, 'task', '.fold/ws/t-4', 3, NULL, 'active', 2, 1765809000000, 1765807680000, NULL, NULL, NULL, NULL, NULL, NULL),
    (5, 5, 15, 3, 'task', '.fold/ws/t-15', 4, NULL, 'active', 0, 1765810200000, 1765809900000, NULL, NULL, NULL, NULL, NULL, NULL),
    (6, 6, 9, 6, 'task', '.fold/ws/t-9', 1, NULL, 'archived', 0, 1765803600000, 1765801560000, 1765806600000, NULL, NULL, NULL, NULL, NULL),
    (7, 7, 14, 6, 'task', '.fold/ws/t-14', 2, NULL, 'archived', 0, 1765807080000, 1765806660000, 1765807500000, NULL, NULL, NULL, NULL, NULL),
    (8, 8, NULL, 1, 'main', '.fold/ws/main', 4, NULL, 'active', 0, 1765811160000, 1765807800000, NULL, NULL, NULL, NULL, NULL, NULL);

INSERT INTO checkpoints (id, number, workspace_id, tree_hash, kind, reason, label, created_at, pruned_at, base_revision_id) VALUES
    (1, 1, 2, 'bf8a63ef29cf981691d009924eebc9a5a1c0488b5c4846864f13e72eb0e45245', 'auto', 'quiet', NULL, 1765812000000, NULL, 3),
    (2, 2, 2, 'dba094307165765ef8b0508aa2e1f292ccf37d44ff3fe8cb4e7681783a392293', 'explicit', 'explicit', 'before the hashing change', 1765813800000, NULL, 3),
    (3, 3, 1, 'f3fd7c90258c3477540d47919a50a64baaf755a440772d12f632dd4a50fbc806', 'auto', 'before_proposal', NULL, 1765802400000, 1765809000000, 1),
    (5, 5, 1, '53e16801237c8ec531b89cdb44e5c034fff71e5c785122dbb57acc57a5e7a0a6', 'explicit', 'before_removal', NULL, 1765807260000, NULL, 1),
    (4, 4, 4, 'b5963b8ee473f880b0ac07fc291071f74bde9917ce01e1ba8b3470f9af7adaa7', 'auto', 'before_sync', NULL, 1765808700000, NULL, 3);
UPDATE workspaces SET sync_checkpoint_id = 4 WHERE id = 4;

INSERT INTO changesets (id, number, workspace_id, task_id, parent_changeset_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES
    (1, 1, 1, 1, NULL, 1, 'd0f631ca1ddba8db3bcfcb9e057cdc98d0379f1bee00e75a545147a27dadd982', 'Add the login form', '{"files_added":0,"files_deleted":0,"files_modified":2}', 'builder', 1765803000000),
    (2, 2, 1, 1, 1, 1, '9c0abe51c6e6655d81de2d044d4fb194931f058c0426c67c7285d8f5657ed64a', 'Label the fields', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder', 1765805400000),
    (3, 3, 3, 3, NULL, 3, '7c1c97df17c066924822b0af09a65251554962c61e23329aed04cd19020dc3b8', 'Style the header', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder', 1765808280000),
    (4, 4, 4, 4, NULL, 3, '0012a3fa000c5dc26ee658c3c58e12cecd58d6455cec3d5621f0c787675b38aa', 'Guard the empty password', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder', 1765808400000),
    (5, 5, 6, 9, NULL, 1, 'd0bf3e6ee1d668de18c9ca200a4f152062f345283ee68cadfe41204f215d75e9', 'Add the sign-out button', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder-2', 1765803300000),
    (6, 6, 7, 14, NULL, 2, '6db53c9d5a2ca72a85ddf3a681c0d9567899f4c48632a2e9b0beeba0d6938485', 'Check the password length', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder-2', 1765807020000),
    (7, 7, 4, 4, NULL, 3, 'f28d5b0d6f8be0da8446dabe79044cb9ed0ffa3150a003936155409fe778b885', 'Catch the crash', '{"files_added":0,"files_deleted":0,"files_modified":1}', 'builder', 1765807740000);

INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, conflicted, close_reason, created_at, updated_at, closed_at, checks_failed) VALUES
    (1, 1, 1, 3, 'Add the login form', 'integrated', 0, NULL, 1765803060000, 1765806600000, 1765806600000, 0),
    (2, 2, 3, 3, 'Style the header', 'open', 0, NULL, 1765808340000, 1765808340000, NULL, 0),
    (3, 3, 4, 3, 'Guard the empty password', 'open', 1, NULL, 1765808460000, 1765808880000, NULL, 0),
    (4, 4, 9, 6, 'Add the sign-out button', 'integrated', 0, NULL, 1765803360000, 1765807200000, 1765807200000, 0),
    (5, 5, 14, 6, 'Check the password length', 'integrated', 0, NULL, 1765807080000, 1765807500000, 1765807500000, 0),
    (6, 6, 4, 3, 'Catch the crash', 'closed', 0, 'Replaced by #P-3.', 1765807800000, 1765808400000, 1765808400000, 1);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, evidence, created_at, created_by, fixed_in_checkout_id, intent_summary, conflict_only, changes_checks_file) VALUES
    (1, 1, 1, 1, 'd0f631ca1ddba8db3bcfcb9e057cdc98d0379f1bee00e75a545147a27dadd982', 1, 'The form renders.', 1765803060000, 'builder', NULL, 'Add a login form.', 0, 0),
    (2, 1, 2, 1, '9c0abe51c6e6655d81de2d044d4fb194931f058c0426c67c7285d8f5657ed64a', 2, 'The fields have labels.', 1765805460000, 'builder', NULL, 'Label the login fields.', 0, 0),
    (3, 2, 1, 3, '7c1c97df17c066924822b0af09a65251554962c61e23329aed04cd19020dc3b8', 3, 'Checked in two browsers.', 1765808340000, 'builder', NULL, NULL, 0, 0),
    (4, 3, 1, 3, '0012a3fa000c5dc26ee658c3c58e12cecd58d6455cec3d5621f0c787675b38aa', 4, 'A test sends an empty password.', 1765808460000, 'builder', NULL, NULL, 0, 1),
    (5, 4, 1, 1, 'd0bf3e6ee1d668de18c9ca200a4f152062f345283ee68cadfe41204f215d75e9', 5, 'Clicked it.', 1765803360000, 'builder-2', NULL, NULL, 0, 0),
    (6, 5, 1, 2, '6db53c9d5a2ca72a85ddf3a681c0d9567899f4c48632a2e9b0beeba0d6938485', 6, 'Unit tests.', 1765807080000, 'builder-2', NULL, NULL, 0, 0),
    (7, 6, 1, 3, 'f28d5b0d6f8be0da8446dabe79044cb9ed0ffa3150a003936155409fe778b885', 7, NULL, 1765807800000, 'builder', NULL, NULL, 0, 0);
INSERT INTO worker_proposals (worker_process_id, proposal_id) VALUES (5, 2);
INSERT INTO proposal_intent_parts (id, version_id, position, name, does) VALUES (1, 1, 1, 'form', 'Render the form.'), (2, 2, 1, 'labels', 'Label each field.');
INSERT INTO proposal_intent_files (part_id, version_id, position, path) VALUES (1, 1, 1, 'web/src/Login.tsx'), (2, 2, 1, 'web/src/Login.tsx');
INSERT INTO proposal_intent_entries (version_id, section, position, text) VALUES (2, 'not_changed', 1, 'The login API.');

INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, proposal_id, state, changed_files, last_activity_at, created_at, closed_at, sync_checkpoint_id, version_id, review_batch_id, directory_removed_at, removal_started_at) VALUES
    (9, 9, 3, 5, 'review', '.fold/ws/review-p-2', 3, 2, 'active', 0, 1765815600000, 1765815300000, NULL, NULL, 3, NULL, NULL, NULL),
    (10, 10, 1, 5, 'review', '.fold/ws/review-p-1', 1, 1, 'abandoned', 0, 1765806000000, 1765805700000, 1765806600000, NULL, 2, NULL, 1765806660000, 1765806660000);

INSERT INTO reviews (id, version_id, reviewer_worker_id, reviewer_human, verdict, body, created_at, review_batch_id, kept_from_review_id) VALUES
    (1, 1, 5, NULL, 'request_changes', 'The fields need labels.', 1765804200000, NULL, NULL),
    (2, 2, 5, NULL, 'approve', 'Looks good.', 1765806000000, NULL, NULL),
    (3, 2, NULL, 'dev', 'comment', 'Nice.', 1765806060000, NULL, NULL),
    (4, 4, 5, NULL, 'request_changes', 'Show a message instead of returning.', 1765808880000, NULL, NULL),
    (5, 5, 5, NULL, 'approve', 'Fine.', 1765806300000, NULL, NULL),
    (6, 6, 5, NULL, 'approve', 'Fine.', 1765807320000, NULL, NULL);
INSERT INTO review_comments (id, number, version_id, review_id, author_worker_id, author_human, path, start_line, end_line, side, reply_to, body, created_at, batch_comment_id) VALUES
    (1, 1, 1, 1, 5, NULL, 'web/src/Login.tsx', 12, 14, 'new', NULL, 'Add a label here.', 1765804200000, NULL),
    (2, 2, 2, 3, NULL, 'dev', NULL, NULL, NULL, NULL, 1, 'Thanks for the labels.', 1765806060000, NULL),
    (3, 3, 4, 4, 5, NULL, 'server/login.rs', 30, 30, 'new', NULL, 'Return an error here.', 1765808880000, NULL),
    (4, 4, 4, 4, 5, NULL, NULL, NULL, NULL, NULL, NULL, 'Add a test too.', 1765808880000, NULL);

INSERT INTO claims (id, kind, task_id, proposal_id, worker_id, acquired_at, renewed_at, stale_at, released_at, release_reason, stale_needs_person_at) VALUES
    (1, 'implementation', 1, NULL, 3, 1765801500000, 1765806300000, NULL, 1765806600000, 'integrated', NULL),
    (2, 'review', NULL, 1, 5, 1765803600000, 1765806000000, NULL, 1765806600000, 'integrated', NULL),
    (3, 'implementation', 2, NULL, 6, 1765807560000, 1765814400000, 1765815000000, NULL, NULL, NULL),
    (4, 'implementation', 3, NULL, 3, 1765807620000, 1765808340000, NULL, NULL, NULL, NULL),
    (5, 'implementation', 4, NULL, 3, 1765807680000, 1765816800000, NULL, NULL, NULL, NULL),
    (6, 'implementation', 7, NULL, 3, 1765809600000, 1765816800000, NULL, NULL, NULL, NULL),
    (7, 'implementation', 15, NULL, 3, 1765809900000, 1765816800000, NULL, NULL, NULL, NULL),
    (8, 'review', NULL, 2, 5, 1765815300000, 1765815600000, NULL, NULL, NULL, NULL),
    (9, 'implementation', 9, NULL, 6, 1765801560000, 1765803600000, NULL, 1765806600000, 'integrated', NULL),
    (10, 'implementation', 14, NULL, 6, 1765806660000, 1765807080000, NULL, 1765807500000, 'integrated', NULL),
    (11, 'implementation', 17, NULL, 3, 1765810320000, 1765810500000, NULL, 1765810500000, 'completed', NULL);

INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, proposal_id, version_id, base_revision_id, tree_hash, actor, title, evidence, state, reason, created_at, finished_at, review_batch_id, intent, changeset_id, cancelled_by, cancel_cause, cancel_stopped_worker) VALUES
    (1, 1, 'proposal', 'create_proposal', 1, 1, 3, NULL, NULL, 1, 'd0f631ca1ddba8db3bcfcb9e057cdc98d0379f1bee00e75a545147a27dadd982', 'builder', 'Add the login form', 'The form renders.', 'running', NULL, 1765803000000, NULL, NULL, '{"summary":"Add a login form.","parts":[{"name":"form","does":"Render the form.","files":["web/src/Login.tsx"]}]}', NULL, NULL, NULL, NULL),
    (2, 2, 'integration', 'integrate', 1, NULL, NULL, 1, 2, 1, '9c0abe51c6e6655d81de2d044d4fb194931f058c0426c67c7285d8f5657ed64a', 'fold', NULL, NULL, 'running', NULL, 1765806480000, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
    (3, 3, 'proposal', 'create_proposal', 4, 4, 3, NULL, NULL, 3, 'f28d5b0d6f8be0da8446dabe79044cb9ed0ffa3150a003936155409fe778b885', 'builder', 'Catch the crash', NULL, 'running', NULL, 1765807740000, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
    (4, 4, 'proposal', 'check', 2, 2, 6, NULL, NULL, 3, 'dba094307165765ef8b0508aa2e1f292ccf37d44ff3fe8cb4e7681783a392293', 'builder-2', NULL, NULL, 'running', NULL, 1765814700000, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO check_results (id, run_id, position, kind, name, required, outcome, exit_code, duration_ms, log, log_bytes, truncated) VALUES
    (1, 1, 0, 'setup', 'install', 1, 'passed', 0, 4200, CAST('installed' AS BLOB), 9, 0),
    (2, 1, 1, 'check', 'test', 1, 'passed', 0, 12000, CAST('12 passed' AS BLOB), 9, 0),
    (3, 2, 0, 'check', 'test', 1, 'passed', 0, 11000, CAST('12 passed' AS BLOB), 9, 0),
    (4, 3, 0, 'check', 'test', 1, 'failed', 1, 9000, CAST('1 failed' AS BLOB), 2048, 1),
    (5, 3, 1, 'check', 'lint', 0, 'not_run', NULL, 0, CAST('' AS BLOB), 0, 0),
    (6, 4, 0, 'check', 'test', 1, 'passed', 0, 10000, CAST('13 passed' AS BLOB), 10, 0);
-- A run ends after its results, as the check runner writes them, and a workspace runs one at a time; run 4 still runs.
UPDATE check_runs SET state = 'passed', finished_at = 1765803060000 WHERE id = 1;
UPDATE check_runs SET state = 'passed', finished_at = 1765806540000 WHERE id = 2;
UPDATE check_runs SET state = 'failed', reason = 'check_failed', finished_at = 1765807800000 WHERE id = 3;
INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, proposal_id, version_id, base_revision_id, tree_hash, actor, title, evidence, state, reason, created_at, finished_at, review_batch_id, intent, changeset_id, cancelled_by, cancel_cause, cancel_stopped_worker) VALUES
    (5, 5, 'proposal', 'update_proposal', 4, 4, 3, 3, NULL, 3, '0012a3fa000c5dc26ee658c3c58e12cecd58d6455cec3d5621f0c787675b38aa', 'builder', NULL, NULL, 'running', NULL, 1765808940000, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
UPDATE check_runs SET state = 'stopped', reason = 'cancelled', finished_at = 1765808940000, cancelled_by = 'human:dev', cancel_cause = 'worker_stop', cancel_stopped_worker = 'builder' WHERE id = 5;

INSERT INTO integrations (id, kind, proposal_id, version_id, remote_commit, result, revision_id, report, actor, created_at, number, changeset_id, message, review_batch_id) VALUES
    (1, 'proposal', 1, 2, NULL, 'succeeded', 2, '{}', 'fold', 1765806600000, 1, NULL, NULL, NULL),
    (2, 'proposal', 4, 5, NULL, 'succeeded', 3, '{}', 'fold', 1765807200000, 2, NULL, NULL, NULL),
    (3, 'proposal', 5, 6, NULL, 'succeeded', 4, '{}', 'fold', 1765807500000, 3, NULL, NULL, NULL),
    (4, 'record', NULL, NULL, NULL, 'succeeded', 5, '{}', 'human:dev', 1765811100000, 4, NULL, 'Fix a typo in the README', NULL),
    (5, 'proposal', 3, 4, NULL, 'conflicted', NULL, '{"proposal":"P-3","version":1,"base_revision":"r3","main_revision":"r4","trees":{"base":"0d9de3abb1b9f7b623987f263238712d7f97c4ded4a65a65d9bd5d7197dd0b27","main":"9c58d1784688e8ef23021fce0fa248147251ff6cff1ed974dd1bcaf54d31736f","version":"0012a3fa000c5dc26ee658c3c58e12cecd58d6455cec3d5621f0c787675b38aa"},"files":[{"path":"server/login.rs","kind":"text","base":{"kind":"file","hash":"572be282e93a02633c9df2e47c0c68107dfa0d4c971d07086a83535cbda88ebf"},"main":{"kind":"file","hash":"a00690c201a43de0d42714ecac024f313f439c0a9b726324b10be2a337dec187"},"version":{"kind":"file","hash":"f19d12a062ea02a1ba3f5c068234296fef04fb1d3a5faeadc15a848ea8a56f6c"},"hunks":[{"base":{"start":30,"count":1,"lines":["    check(password)?;\n"]},"main":{"start":30,"count":1,"lines":["    check(&password)?;\n"]},"version":{"start":30,"count":2,"lines":["    if password.is_empty() { return Err(Empty); }\n","    check(password)?;\n"]}}]}]}', 'fold', 1765808820000, 5, NULL, NULL, NULL);
INSERT INTO integration_requests (id, proposal_id, version, expected_version, actor, created_at, ended_at) VALUES
    (1, 1, 2, 2, 'review-lead', 1765806300000, 1765806600000);
INSERT INTO checkout (id, tree_hash, revision_id, human_change_id, updated_at) VALUES (1, '21d35fb6f43c5ae580d04ea7a7ab2e07c7d0667b83ec1d25349a388a8789a1a8', 5, NULL, 1765811100000);

INSERT INTO completions (id, task_id, kind, integration_id, created_at) VALUES
    (1, 9, 'integration', 2, 1765806600000),
    (2, 8, 'children', NULL, 1765806600000),
    (3, 1, 'integration', 1, 1765807200000),
    (4, 14, 'integration', 3, 1765807500000),
    (5, 11, 'human', NULL, 1765803600000),
    (6, 17, 'check', NULL, 1765810500000);
INSERT INTO task_reopens (id, task_id, completion_id, reopened_by_agent_id, reopened_by_human, user_words, created_at, defect, how_found, evidence) VALUES
    (1, 14, 4, NULL, 'dev', NULL, 1765811400000, 'Passwords of 8 characters are refused.', 'Signing up by hand.', 'The form says too short for abcdefgh.');
INSERT INTO task_reports (id, task_id, worker_id, note, created_at) VALUES
    (1, 17, 3, 'The text is in the docs folder.', 1765810440000);
UPDATE task_reports SET resolution = 'completed', resolved_by = 'web-lead', resolved_at = 1765810500000 WHERE id = 1;
INSERT INTO flow_tests (id, task_id, passed, evidence, recorded_by_agent_id, recorded_by_human, created_at) VALUES
    (1, 16, 0, 'The welcome page shows no text.', NULL, 'dev', 1765810800000);

INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_worker_id, sender_human, task_id, proposal_id, body, created_at, request_id, asks_human, no_reply) VALUES
    (1, 1, 1, NULL, 'human', NULL, 'dev', NULL, NULL, 'Plan the login work.', 1765800300000, NULL, 0, 0),
    (2, 2, 1, 1, 'worker', 1, NULL, NULL, NULL, 'I made the plan login.', 1765800480000, NULL, 0, 0),
    (3, 3, 3, NULL, 'worker', 6, NULL, 2, NULL, 'Which hash should the API use?', 1765807860000, NULL, 1, 0),
    (4, 4, 3, 3, 'human', NULL, 'dev', 2, NULL, 'argon2, and keep the salt.', 1765807980000, NULL, 0, 0),
    (5, 5, 5, NULL, 'worker', 5, NULL, 3, 2, 'Is the blue in the header on brand?', 1765815480000, NULL, 1, 0),
    (6, 6, 6, NULL, 'fold', NULL, NULL, 3, 2, 'reviewer asks the humans about #T-3.', 1765815480000, NULL, 0, 1),
    (7, 7, 7, NULL, 'worker', 3, NULL, 4, 3, 'I pushed a new version of #P-3.', 1765808940000, NULL, 0, 0),
    (8, 8, 8, NULL, 'worker', 2, NULL, NULL, NULL, 'Everyone: main is at #r5.', 1765811160000, 1, 0, 0);
INSERT INTO message_recipients (id, message_id, worker_id, human, addressed_as, delivered_at, acked_at, pushed_at, forwarded_to, forwarded_at) VALUES
    (1, 1, 1, NULL, 'agent', 1765800300000, 1765800360000, 1765800300000, NULL, NULL),
    (2, 2, NULL, 'dev', 'human', 1765800480000, 1765800540000, NULL, NULL, NULL),
    (3, 3, NULL, 'dev', 'humans', 1765807860000, NULL, NULL, NULL, NULL),
    (4, 4, 6, NULL, 'worker', 1765807980000, 1765808040000, 1765807980000, NULL, NULL),
    (5, 5, NULL, 'dev', 'humans', 1765815480000, NULL, NULL, NULL, NULL),
    (6, 6, 1, NULL, 'agent', 1765815480000, NULL, NULL, NULL, NULL),
    (7, 7, 5, NULL, 'agent', 1765808940000, 1765809000000, NULL, 4, 1765808940000),
    (8, 8, 3, NULL, 'all', 1765811160000, NULL, NULL, NULL, NULL),
    (9, 8, 4, NULL, 'all', 1765811160000, 1765811220000, NULL, NULL, NULL);
INSERT INTO message_questions (message_id, position, text, header) VALUES
    (3, 1, 'Which hash?', 'Hash'),
    (3, 2, 'Keep the salt?', NULL);
INSERT INTO message_question_choices (message_id, question, position, label, description) VALUES
    (3, 1, 1, 'argon2', 'Slow on purpose.'),
    (3, 1, 2, 'bcrypt', NULL);
INSERT INTO message_answers (id, reply_id, ask_id, round, question, answer, relayed_by, user_words) VALUES
    (1, 4, 3, 0, 1, 'argon2', NULL, NULL),
    (2, 4, 3, 0, 2, 'yes', NULL, NULL);
INSERT INTO message_ask_notices (id, ask_id, notice_id, created_at) VALUES (1, 5, 6, 1765815480000);

INSERT INTO worker_turns (id, worker_process_id, role, area_id, task_id, proposal_id, model, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at) VALUES
    (1, 1, 'main', NULL, NULL, NULL, 'opus', 350000, 12000, 3000, 80000, 10000, 0, 0, 1765800480000),
    (2, 2, 'area_lead', 2, NULL, NULL, 'sonnet', 160000, 9000, 2500, 50000, 6000, 0, 0, 1765800720000),
    (3, 3, 'task_worker', 2, 1, NULL, 'sonnet', 420000, 20000, 6000, 140000, 18000, 0, 0, 1765803000000),
    (4, 3, 'task_worker', 2, 1, NULL, 'sonnet', 300000, 15000, 4000, 100000, 12000, 0, 0, 1765805400000),
    (5, 5, 'reviewer', NULL, NULL, 1, 'opus', 520000, 25000, 5000, 150000, 20000, 0, 0, 1765804200000),
    (6, 3, 'task_worker', 2, 4, NULL, 'sonnet', 90000, 4000, 1000, 30000, 4000, 1, 1, 1765808940000),
    (7, 6, 'task_worker', 2, 2, NULL, 'opus', 900000, 30000, 9000, 260000, 30000, 0, 0, 1765814400000),
    (8, 4, 'review_lead', NULL, NULL, NULL, NULL, 0, 0, 0, 0, 0, 1, 0, 1765806000000);

INSERT INTO task_plans (id, name, author_agent_id, author_human, summary, approval, approved_at, state, created_at, updated_at, published_at) VALUES
    (1, 'login', 1, NULL, 'The login flow in three tasks.', 'The user said: yes, publish it.', 1765800540000, 'published', 1765800480000, 1765800540000, 1765800540000),
    (2, 'docs', 1, NULL, 'Docs for the new pages.', NULL, NULL, 'drafting', 1765811400000, 1765811460000, NULL);
INSERT INTO task_plan_tasks (id, plan_id, task_number, key, created_at) VALUES
    (1, 1, 5, 'login', 1765800540000), (2, 1, 1, 'form', 1765800540000), (3, 1, 2, 'api', 1765800540000);
INSERT INTO task_plan_draft_tasks (id, plan_id, key, position, title, description, kind, parent_key, parent_task_number, human_review, human_reviewer, human_review_reason, hold_reason, main_approves, created_at, feature) VALUES
    (1, 2, 'guide', 1, 'Write the login guide', 'For new users.', 'no_proposal', NULL, 5, 0, NULL, NULL, NULL, 0, 1765811400000, 0),
    (2, 2, 'review', 2, 'Review the guide', '', 'human', NULL, NULL, 1, 'dev', 'Tone.', NULL, 0, 1765811400000, 0);
INSERT INTO task_plan_draft_needs (id, draft_task_id, position, needs_key, needs_task_number) VALUES
    (1, 2, 1, 'guide', NULL), (2, 1, 1, NULL, 1);
INSERT INTO task_plan_draft_labels (id, draft_task_id, position, label) VALUES (1, 1, 1, 'web');
INSERT INTO task_plan_draft_checklist_items (id, draft_task_id, position, text, checklist) VALUES (1, 1, 1, 'Add screenshots', 'Steps');

INSERT INTO events (seq, type, actor, task_id, proposal_id, workspace_id, revision_id, data, created_at, message_id, reason) VALUES
    (1, 'task.created', 'web-lead', 1, NULL, NULL, NULL, '{"labels":["web"]}', 1765800600000, NULL, NULL),
    (2, 'workspace.created', 'builder', 1, NULL, 1, 1, '{"path":".fold/ws/t-1","worker":"builder"}', 1765801500000, NULL, NULL),
    (3, 'proposal.opened', 'builder', 1, 1, 1, 1, '{"version":1,"changeset":"C-1","author":"builder"}', 1765803060000, NULL, NULL),
    (4, 'review.submitted', 'reviewer', 1, 1, NULL, NULL, '{"verdict":"approve","version":2,"comments":0}', 1765806000000, NULL, NULL),
    (5, 'integration.succeeded', 'fold', 1, 1, NULL, 2, '{"integration":"i-1","kind":"proposal","version":2}', 1765806600000, NULL, NULL),
    (6, 'task.status_changed', 'fold', 1, NULL, NULL, NULL, '{"from":"review","to":"done"}', 1765807200000, NULL, NULL),
    (7, 'message.sent', 'builder-2', 2, NULL, NULL, NULL, '{"message":"m-3","thread":"m-3","reply_to":null,"recipients":["human:dev"]}', 1765807860000, 3, NULL),
    (8, 'task.reopened', 'human:dev', 14, NULL, NULL, NULL, '{}', 1765811400000, NULL, NULL),
    (9, 'checks.started', 'builder-2', 2, NULL, 2, 3, '{"run":"cr-4","stage":"proposal","purpose":"check"}', 1765814700000, NULL, NULL);

INSERT INTO counters (kind, next) VALUES
    ('task', 18), ('proposal', 7), ('changeset', 8), ('revision', 6), ('workspace', 11), ('checkpoint', 6),
    ('message', 9), ('comment', 5), ('integration', 6), ('checklist_item', 7), ('request', 3), ('check_run', 6);
