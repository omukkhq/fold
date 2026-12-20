-- A change of Claude configuration directory ends the old session, not the assignment.
CREATE TABLE worker_previous_sessions_new (
    id INTEGER PRIMARY KEY,
    worker_process_id INTEGER NOT NULL REFERENCES worker_processes (id),
    session_id TEXT NOT NULL UNIQUE CONSTRAINT worker_previous_sessions_session_present CHECK (session_id <> ''),
    reason TEXT NOT NULL CONSTRAINT worker_previous_sessions_reason_values CHECK (reason IN ('handoff', 'lost', 'requested', 'account_changed')),
    ended_at INTEGER NOT NULL
);

INSERT INTO worker_previous_sessions_new (id, worker_process_id, session_id, reason, ended_at)
SELECT id, worker_process_id, session_id, reason, ended_at FROM worker_previous_sessions;

DROP TABLE worker_previous_sessions;
ALTER TABLE worker_previous_sessions_new RENAME TO worker_previous_sessions;

CREATE INDEX worker_previous_sessions_worker ON worker_previous_sessions (worker_process_id, id);

CREATE TRIGGER worker_previous_sessions_no_update BEFORE UPDATE ON worker_previous_sessions
BEGIN
    SELECT RAISE(ABORT, 'worker_previous_sessions is append-only');
END;

CREATE TRIGGER worker_previous_sessions_no_delete BEFORE DELETE ON worker_previous_sessions
BEGIN
    SELECT RAISE(ABORT, 'worker_previous_sessions is append-only');
END;

-- Each launch records its own binding. A named native login has an opaque host ID; default and token accounts share the same Claude home (NULL). No route is inferred for a launch that predates this history.
CREATE TABLE worker_session_routes (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    worker_process_id INTEGER NOT NULL,
    session_id TEXT NOT NULL CHECK (session_id <> ''),
    started_at INTEGER NOT NULL CHECK (started_at BETWEEN -62167219200000 AND 253402300799999),
    pid INTEGER CHECK (pid BETWEEN 1 AND 4294967295),
    account TEXT NOT NULL CONSTRAINT worker_session_routes_account CHECK (
        length(account) BETWEEN 1 AND 32 AND instr(account, char(0)) = 0
        AND account GLOB '[a-z0-9]*' AND account NOT GLOB '*[^a-z0-9_-]*'
        AND account <> 'system-default'
    ),
    account_added_at INTEGER CHECK (account_added_at BETWEEN -62167219200000 AND 253402300799999),
    native_key TEXT CONSTRAINT worker_session_routes_native_key CHECK (
        native_key IS NULL OR (account <> 'default' AND length(native_key) = 32
        AND instr(native_key, char(0)) = 0 AND native_key NOT GLOB '*[^0-9a-f]*')
    ),
    model TEXT CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    advisor TEXT CHECK (length(CAST(advisor AS BLOB)) BETWEEN 1 AND 128),
    CONSTRAINT worker_session_routes_stamp CHECK ((account = 'default') = (account_added_at IS NULL))
) STRICT;

CREATE INDEX worker_session_routes_worker ON worker_session_routes (worker_process_id, session_id, id);
CREATE INDEX worker_session_routes_session ON worker_session_routes (session_id);

-- The worker can move on to another session and PID. Check them at insertion, not with a foreign key that would tie a historical launch to the current process.
CREATE TRIGGER worker_session_routes_launch BEFORE INSERT ON worker_session_routes
BEGIN
    SELECT RAISE(ABORT, 'worker_session_routes stale launch')
    WHERE NOT EXISTS (
        SELECT 1 FROM worker_processes
        WHERE id = NEW.worker_process_id AND state = 'starting'
            AND session_id = NEW.session_id AND started_at = NEW.started_at AND pid IS NEW.pid
    ) OR EXISTS (SELECT 1 FROM worker_previous_sessions WHERE session_id = NEW.session_id);

    SELECT RAISE(ABORT, 'worker_session_routes session boundary')
    WHERE EXISTS (
        SELECT 1 FROM worker_session_routes
        WHERE id = (SELECT min(id) FROM worker_session_routes WHERE session_id = NEW.session_id)
            AND (worker_process_id <> NEW.worker_process_id OR native_key IS NOT NEW.native_key
                OR (native_key IS NOT NULL AND account <> NEW.account))
    );

    -- REPLACE can bypass a delete trigger when recursive triggers are off.
    SELECT RAISE(ABORT, 'worker_session_routes is append-only')
    WHERE EXISTS (SELECT 1 FROM worker_session_routes WHERE id = NEW.id);
END;

CREATE TRIGGER worker_session_routes_no_update BEFORE UPDATE ON worker_session_routes
BEGIN
    SELECT RAISE(ABORT, 'worker_session_routes is append-only');
END;

CREATE TRIGGER worker_session_routes_no_delete BEFORE DELETE ON worker_session_routes
BEGIN
    SELECT RAISE(ABORT, 'worker_session_routes is append-only');
END;
