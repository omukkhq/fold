-- A worker that a person moves to another runtime leaves its session for a new one, never taking the old runtime's transcript along. The reason check of `worker_previous_sessions` lives in its table definition, so the table is made again with its rows, ids, index and triggers.

CREATE TABLE worker_previous_sessions_copy AS SELECT * FROM worker_previous_sessions;

DROP TABLE worker_previous_sessions;

CREATE TABLE worker_previous_sessions (
    id INTEGER PRIMARY KEY,
    worker_process_id INTEGER NOT NULL REFERENCES worker_processes (id),
    session_id TEXT NOT NULL UNIQUE CONSTRAINT worker_previous_sessions_session_present CHECK (session_id <> ''),
    reason TEXT NOT NULL CONSTRAINT worker_previous_sessions_reason_values CHECK (reason IN ('handoff', 'lost', 'requested', 'account_changed', 'runtime_changed')),
    ended_at INTEGER NOT NULL
);

INSERT INTO worker_previous_sessions (id, worker_process_id, session_id, reason, ended_at)
SELECT id, worker_process_id, session_id, reason, ended_at FROM worker_previous_sessions_copy;

DROP TABLE worker_previous_sessions_copy;

CREATE INDEX worker_previous_sessions_worker ON worker_previous_sessions (worker_process_id, id);

CREATE TRIGGER worker_previous_sessions_no_update BEFORE UPDATE ON worker_previous_sessions
BEGIN
    SELECT RAISE(ABORT, 'worker_previous_sessions is append-only');
END;

CREATE TRIGGER worker_previous_sessions_no_delete BEFORE DELETE ON worker_previous_sessions
BEGIN
    SELECT RAISE(ABORT, 'worker_previous_sessions is append-only');
END;

-- A person's confirmed move of a running assignment to its role's runtime and model. While `applied_at` is null the move waits for the worker's next safe boundary in the session the person confirmed, and for a lead or the supervised main for the turn after fold asked it for a hand-off note (`asked_turns`, its turn count at the ask); once fold applied it, the row keeps the runtime and model the worker left until a turn on the new ones ends, so a start that fails on them keeps the assignment and waits for a person.
CREATE TABLE worker_runtime_moves (
    worker_process_id INTEGER PRIMARY KEY REFERENCES worker_processes (id),
    session_id TEXT NOT NULL CONSTRAINT worker_runtime_moves_session_present CHECK (session_id <> ''),
    from_runtime TEXT NOT NULL CONSTRAINT worker_runtime_moves_from_runtime CHECK (from_runtime IN ('claude', 'omp')),
    from_model TEXT,
    runtime TEXT NOT NULL CONSTRAINT worker_runtime_moves_runtime CHECK (runtime IN ('claude', 'omp')),
    model TEXT CONSTRAINT worker_runtime_moves_omp_model CHECK (runtime <> 'omp' OR model IS NOT NULL),
    requested_at INTEGER NOT NULL,
    asked_turns INTEGER CONSTRAINT worker_runtime_moves_asked_turns_count CHECK (asked_turns >= 0),
    applied_at INTEGER
);
