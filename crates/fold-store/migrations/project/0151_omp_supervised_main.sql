-- The omp supervised main joins the omp reviewer, task worker, area lead and review lead, so every role can run on omp. The runtime check of `worker_processes` lives in its table definition, so the table is made again with its rows, ids, indexes and triggers. The rows that refer to its rows lose their parent for a moment between the drop and the copy back, so their foreign key checks wait for the commit.

PRAGMA defer_foreign_keys = ON;

CREATE TABLE worker_processes_copy AS SELECT * FROM worker_processes;

DROP TABLE worker_processes;

CREATE TABLE worker_processes (
    id INTEGER PRIMARY KEY,
    agent_id INTEGER NOT NULL UNIQUE REFERENCES agents (id),
    role TEXT NOT NULL CONSTRAINT worker_processes_role_values CHECK (role IN ('area_lead', 'review_lead', 'task_worker', 'reviewer', 'main')),
    area_id INTEGER REFERENCES areas (id),
    model TEXT,
    session_id TEXT NOT NULL UNIQUE CONSTRAINT worker_processes_session_present CHECK (session_id <> ''),
    pid INTEGER,
    state TEXT NOT NULL CONSTRAINT worker_processes_state_values CHECK (state IN ('starting', 'working', 'idle', 'stopping', 'stopped', 'failed')),
    started_by TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    stopped_at INTEGER,
    idle_since INTEGER,
    turns INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_processes_turns_count CHECK (turns >= 0),
    cost_micro_usd INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_processes_cost_count CHECK (cost_micro_usd >= 0),
    cache_read_tokens INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_processes_cache_read_count CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_processes_cache_write_count CHECK (cache_write_tokens >= 0),
    context_tokens INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_processes_context_count CHECK (context_tokens >= 0),
    exit_code INTEGER,
    handoff_asked_at INTEGER,
    handoff_asked_turns INTEGER CONSTRAINT worker_processes_handoff_asked_turns_count CHECK (handoff_asked_turns >= 0),
    failed_reason TEXT
        CONSTRAINT worker_processes_failed_reason_only_failed CHECK (failed_reason IS NULL OR state = 'failed'),
    last_error TEXT
        CONSTRAINT worker_processes_last_error_length CHECK (last_error IS NULL OR length(last_error) BETWEEN 1 AND 1000),
    last_error_at INTEGER
        CONSTRAINT worker_processes_last_error_at_iff_error CHECK ((last_error IS NULL) = (last_error_at IS NULL)),
    failed_turns INTEGER NOT NULL DEFAULT 0
        CONSTRAINT worker_processes_failed_turns_count CHECK (failed_turns >= 0),
    session_cost_micro_usd INTEGER NOT NULL DEFAULT 0
        CONSTRAINT worker_processes_session_cost_count CHECK (session_cost_micro_usd >= 0), held_at INTEGER
    CONSTRAINT worker_processes_held_only_stopped_main CHECK (held_at IS NULL OR (role = 'main' AND state IN ('stopping', 'stopped', 'failed'))), fold_fingerprint TEXT
    CONSTRAINT worker_processes_fold_fingerprint_length CHECK (fold_fingerprint IS NULL OR length(fold_fingerprint) BETWEEN 1 AND 200), parked_by INTEGER REFERENCES agents (id), parked_for TEXT, parked_at INTEGER
    CONSTRAINT worker_processes_parked_only_ended CHECK (
        (parked_at IS NULL AND parked_by IS NULL AND parked_for IS NULL)
        OR (parked_at IS NOT NULL AND parked_by IS NOT NULL AND parked_for IS NOT NULL AND parked_for <> '' AND state IN ('stopping', 'stopped', 'failed'))
    ), wait_reason TEXT
    CONSTRAINT worker_processes_wait_reason CHECK (wait_reason IS NULL OR wait_reason IN ('network', 'usage_limit', 'login')), wait_limit TEXT
    CONSTRAINT worker_processes_wait_limit CHECK (
        (wait_limit IS NULL) = (wait_reason IS NULL OR wait_reason IN ('network', 'login'))
        AND (wait_limit IS NULL OR wait_limit IN ('session', 'weekly', 'opus', 'sonnet', 'usage'))
    ), wait_since INTEGER
    CONSTRAINT worker_processes_wait_since_iff_reason CHECK ((wait_since IS NULL) = (wait_reason IS NULL)), wait_tried_at INTEGER
    CONSTRAINT worker_processes_wait_tried_at_iff_reason CHECK ((wait_tried_at IS NULL) = (wait_reason IS NULL)), wait_tries INTEGER NOT NULL DEFAULT 0
    CONSTRAINT worker_processes_wait_tries_count CHECK (wait_tries >= 0 AND (wait_reason IS NOT NULL OR wait_tries = 0)), wait_reset TEXT
    CONSTRAINT worker_processes_wait_reset CHECK (
        wait_reset IS NULL OR (wait_limit IS NOT NULL AND length(wait_reset) BETWEEN 1 AND 64)
    ), wait_resets_at INTEGER
    CONSTRAINT worker_processes_wait_resets_at CHECK (wait_resets_at IS NULL OR wait_limit IS NOT NULL), wait_account TEXT
    CONSTRAINT worker_processes_wait_account CHECK (
        (wait_account IS NULL) = (wait_reason IS NOT 'login')
        AND (wait_account IS NULL OR length(wait_account) BETWEEN 1 AND 32)
    ), parked_on_waits INTEGER NOT NULL DEFAULT 0
    CONSTRAINT worker_processes_parked_on_waits_flag CHECK (parked_on_waits = 0 OR (parked_on_waits = 1 AND parked_at IS NOT NULL)), requested_model TEXT, wait_route_id INTEGER REFERENCES worker_session_routes (id)
    CONSTRAINT worker_processes_wait_route CHECK (
        wait_route_id IS NULL OR (wait_reason IS NOT NULL AND wait_reason IN ('login', 'usage_limit'))
    ), planned_runtime TEXT NOT NULL DEFAULT 'claude'
    CONSTRAINT worker_processes_planned_runtime CHECK (
        planned_runtime = 'claude' OR (planned_runtime = 'omp' AND role IN ('reviewer', 'task_worker', 'area_lead', 'review_lead', 'main'))
    ), planned_model TEXT
    CONSTRAINT worker_processes_planned_model CHECK (
        planned_runtime <> 'omp' OR planned_model IS NOT NULL
    ), planned_api TEXT
    CONSTRAINT worker_processes_planned_api CHECK (planned_api IS NULL OR planned_runtime = 'omp'), planned_base_url TEXT
    CONSTRAINT worker_processes_planned_base_url CHECK ((planned_api IS NULL) = (planned_base_url IS NULL)), turn_task_id INTEGER REFERENCES tasks (id) ON DELETE SET NULL, turn_version_id INTEGER REFERENCES proposal_versions (id), omp_registered_session TEXT
    CONSTRAINT worker_processes_omp_registered_session CHECK (omp_registered_session <> ''), turn_rework_cause TEXT
    CONSTRAINT worker_processes_turn_rework_cause CHECK (
        turn_rework_cause IN ('changes', 'checks', 'both')
    ), goal_stop_id INTEGER REFERENCES goal_controls (id) CONSTRAINT worker_processes_goal_stop_ended CHECK (
    goal_stop_id IS NULL OR (role = 'task_worker' AND state IN ('stopping', 'stopped', 'failed'))
), stop_reason TEXT
    CONSTRAINT worker_processes_stop_reason CHECK (
        stop_reason IS NULL OR (stop_reason IN ('cost_cap', 'context_exhausted') AND last_error IS NOT NULL)
    ), removed_session TEXT
    CONSTRAINT worker_processes_removed_session CHECK (removed_session <> ''),
    CONSTRAINT worker_processes_area_of_role CHECK ((role IN ('area_lead', 'task_worker')) = (area_id IS NOT NULL)),
    CONSTRAINT worker_processes_stopped_at_iff_ended CHECK ((state IN ('stopped', 'failed')) = (stopped_at IS NOT NULL)),
    CONSTRAINT worker_processes_idle_since_iff_idle CHECK ((state = 'idle') = (idle_since IS NOT NULL))
);

INSERT INTO worker_processes SELECT * FROM worker_processes_copy;

DROP TABLE worker_processes_copy;

CREATE INDEX worker_processes_goal_stop ON worker_processes (goal_stop_id) WHERE goal_stop_id IS NOT NULL;

CREATE UNIQUE INDEX worker_processes_one_main ON worker_processes (role) WHERE role = 'main';

CREATE UNIQUE INDEX worker_processes_one_review_lead ON worker_processes (role) WHERE role = 'review_lead';

CREATE INDEX worker_processes_parked_on_waits ON worker_processes (id) WHERE parked_on_waits = 1;

CREATE INDEX worker_processes_role_state ON worker_processes (role, state);

CREATE INDEX worker_processes_state ON worker_processes (state);

CREATE INDEX worker_processes_state_stopped_at ON worker_processes (state, stopped_at);

CREATE TRIGGER worker_processes_fixed BEFORE UPDATE ON worker_processes
WHEN NEW.agent_id <> OLD.agent_id OR NEW.role <> OLD.role OR NEW.area_id IS NOT OLD.area_id
    OR NEW.started_by <> OLD.started_by
    OR (NEW.session_id <> OLD.session_id AND NEW.state <> 'starting')
BEGIN
    SELECT RAISE(ABORT, 'worker_processes_fixed');
END;

CREATE TRIGGER worker_processes_no_delete BEFORE DELETE ON worker_processes
BEGIN
    SELECT RAISE(ABORT, 'worker_processes keeps every worker');
END;

CREATE TRIGGER worker_processes_no_initial_wait_route BEFORE INSERT ON worker_processes
WHEN NEW.wait_route_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'worker_processes_wait_route');
END;

CREATE TRIGGER worker_processes_wait_launch BEFORE UPDATE OF wait_route_id, wait_account, wait_reason ON worker_processes
WHEN NEW.wait_route_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM worker_session_routes r
    WHERE r.id = NEW.wait_route_id AND r.worker_process_id = NEW.id
      AND r.session_id = NEW.session_id AND r.started_at = NEW.started_at AND r.pid IS NEW.pid
      AND (NEW.wait_account IS NULL OR r.account = NEW.wait_account)
)
BEGIN
    SELECT RAISE(ABORT, 'worker_processes_wait_route');
END;

CREATE TRIGGER worker_turn_clear AFTER UPDATE OF state, session_id ON worker_processes
WHEN (NEW.state IN ('starting', 'idle') OR NEW.session_id <> OLD.session_id)
    AND (NEW.turn_task_id IS NOT NULL OR NEW.turn_version_id IS NOT NULL OR NEW.turn_rework_cause IS NOT NULL)
BEGIN
    UPDATE worker_processes
    SET turn_task_id = NULL, turn_version_id = NULL, turn_rework_cause = NULL
    WHERE id = NEW.id;
END;

CREATE TRIGGER worker_turn_start AFTER UPDATE OF state ON worker_processes
WHEN NEW.state = 'working' AND OLD.state IN ('starting', 'idle')
    AND NEW.role IN ('task_worker', 'reviewer')
BEGIN
    UPDATE worker_processes
    SET (turn_task_id, turn_version_id, turn_rework_cause) = (
        SELECT b.task_id, (
            SELECT v.id FROM proposal_versions v
            WHERE v.proposal_id = COALESCE(b.proposal_id, (
                SELECT p.id FROM proposals p
                JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = b.agent_id
                WHERE p.task_id = b.task_id AND p.state = 'open'
                    AND (p.checks_failed OR (
                        SELECT verdict FROM proposal_verdicts WHERE proposal_id = p.id
                    ) = 'request_changes')
            ))
            ORDER BY v.version DESC LIMIT 1
        ), CASE WHEN b.proposal_id IS NULL THEN (
            SELECT CASE WHEN p.checks_failed AND f.verdict = 'request_changes' THEN 'both'
                        WHEN p.checks_failed THEN 'checks'
                        ELSE 'changes' END
            FROM proposals p
            JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = b.agent_id
            LEFT JOIN proposal_verdicts f ON f.proposal_id = p.id
            WHERE p.task_id = b.task_id AND p.state = 'open'
                AND (p.checks_failed OR f.verdict = 'request_changes')
        ) END
        FROM worker_turn_subjects b WHERE b.id = NEW.id
    )
    WHERE id = NEW.id;
END;
