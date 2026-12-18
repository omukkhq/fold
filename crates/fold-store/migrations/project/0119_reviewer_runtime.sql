-- An assignment keeps its role selection across stops and fresh sessions. The worker's displayed model is an observation, not a request. For old workers recover the last launch choice, never the project's current role settings.
ALTER TABLE worker_processes ADD COLUMN planned_runtime TEXT NOT NULL DEFAULT 'claude'
    CONSTRAINT worker_processes_planned_runtime CHECK (
        planned_runtime = 'claude' OR (planned_runtime = 'omp' AND role = 'reviewer')
    );

ALTER TABLE worker_processes ADD COLUMN planned_model TEXT
    CONSTRAINT worker_processes_planned_model CHECK (
        planned_runtime <> 'omp' OR planned_model IS NOT NULL
    );

-- The destination omp reported the first time the assignment ran its model: the wire API and base URL. A later launch of the same assignment must report the same; an explicit move to new settings clears it.
ALTER TABLE worker_processes ADD COLUMN planned_api TEXT
    CONSTRAINT worker_processes_planned_api CHECK (planned_api IS NULL OR planned_runtime = 'omp');

ALTER TABLE worker_processes ADD COLUMN planned_base_url TEXT
    CONSTRAINT worker_processes_planned_base_url CHECK ((planned_api IS NULL) = (planned_base_url IS NULL));

UPDATE worker_processes
SET planned_model = coalesce((
    SELECT model FROM worker_session_routes
    WHERE worker_process_id = worker_processes.id ORDER BY id DESC LIMIT 1
), requested_model);

-- All earlier launches were Claude. Add the column in place: held waits reference these exact route IDs, including those of superseded sessions. The daemon checks which models a runtime accepts.
ALTER TABLE worker_session_routes ADD COLUMN runtime TEXT NOT NULL DEFAULT 'claude'
    CONSTRAINT worker_session_routes_runtime CHECK (
        runtime = 'claude' OR (runtime = 'omp' AND native_key IS NOT NULL
            AND model IS NOT NULL AND advisor IS NULL)
    );

-- Check the assignment at launch, not when reading historical routes. Even a colliding native key across providers must never permit a transcript resume.
DROP TRIGGER worker_session_routes_launch;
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
