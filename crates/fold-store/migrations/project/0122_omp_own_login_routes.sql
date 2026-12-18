-- omp's own login is the account `default` of an omp role, and its launches carry the session key that its login's identity gives. Claude Code's own login still has no key. The key's check lives in the table definition, so the table is made again with its rows, ids and triggers; the waits and turns that refer to its rows lose their parent between the drop and the copy back, so their foreign key checks wait for the commit.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE worker_session_routes_copy AS SELECT * FROM worker_session_routes;

DROP TABLE worker_session_routes;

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
        native_key IS NULL OR (length(native_key) = 32
        AND instr(native_key, char(0)) = 0 AND native_key NOT GLOB '*[^0-9a-f]*')
    ),
    model TEXT CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    advisor TEXT CHECK (length(CAST(advisor AS BLOB)) BETWEEN 1 AND 128),
    runtime TEXT NOT NULL DEFAULT 'claude'
        CONSTRAINT worker_session_routes_runtime CHECK (
            runtime = 'claude' OR (runtime = 'omp' AND native_key IS NOT NULL
                AND model IS NOT NULL AND advisor IS NULL)
        ),
    CONSTRAINT worker_session_routes_stamp CHECK ((account = 'default') = (account_added_at IS NULL)),
    CONSTRAINT worker_session_routes_default_key CHECK (
        native_key IS NULL OR account <> 'default' OR runtime = 'omp'
    )
) STRICT;

INSERT INTO worker_session_routes
    (id, worker_process_id, session_id, started_at, pid, account, account_added_at, native_key, model, advisor, runtime)
SELECT id, worker_process_id, session_id, started_at, pid, account, account_added_at, native_key, model, advisor, runtime
FROM worker_session_routes_copy;

DROP TABLE worker_session_routes_copy;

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
            AND planned_runtime = NEW.runtime
    ) OR EXISTS (SELECT 1 FROM worker_previous_sessions WHERE session_id = NEW.session_id);

    SELECT RAISE(ABORT, 'worker_session_routes session boundary')
    WHERE EXISTS (
        SELECT 1 FROM worker_session_routes
        WHERE id = (SELECT min(id) FROM worker_session_routes WHERE session_id = NEW.session_id)
            AND (worker_process_id <> NEW.worker_process_id OR runtime <> NEW.runtime
                OR native_key IS NOT NEW.native_key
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
