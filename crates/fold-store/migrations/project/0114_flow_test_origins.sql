-- A folder or marker left by an older daemon can reserve a suffix even if its revision is not in this project. It never issues an origin.
CREATE TABLE main_copy_counters (
    revision_number INTEGER PRIMARY KEY CHECK (revision_number BETWEEN 0 AND 4294967295),
    last_number INTEGER NOT NULL CHECK (last_number BETWEEN 1 AND 4294967295)
);

-- id orders starts, not registrations: making the copy can take long enough for a second test to start and finish. The immutable revision supplies both the public revision number and the exact tree.
CREATE TABLE flow_test_captures (
    id INTEGER PRIMARY KEY,
    revision_id INTEGER NOT NULL REFERENCES revisions (id),
    completion_id INTEGER REFERENCES completions (id),
    captured_at INTEGER NOT NULL,
    copy_number INTEGER CHECK (copy_number BETWEEN 1 AND 4294967295),
    agent_id INTEGER REFERENCES agents (id),
    task_id INTEGER REFERENCES tasks (id),
    human TEXT CHECK (trim(human) <> ''),
    CONSTRAINT flow_test_captures_source CHECK (
        (agent_id IS NOT NULL AND copy_number IS NOT NULL AND task_id IS NULL AND human IS NULL)
        OR (agent_id IS NULL AND copy_number IS NULL AND task_id IS NOT NULL AND human IS NOT NULL)
    ),
    UNIQUE (revision_id, copy_number)
);

CREATE INDEX flow_test_captures_task ON flow_test_captures (task_id) WHERE task_id IS NOT NULL;

CREATE TRIGGER flow_test_captures_no_update BEFORE UPDATE ON flow_test_captures
BEGIN
    SELECT RAISE(ABORT, 'flow_test_captures is append-only');
END;

CREATE TRIGGER flow_test_captures_no_delete BEFORE DELETE ON flow_test_captures
BEGIN
    SELECT RAISE(ABORT, 'flow_test_captures is append-only');
END;

-- Only a successful placement or a human start issues a public reference. Cleanup removes neither this row nor its capture.
CREATE TABLE flow_test_origins (
    origin TEXT NOT NULL PRIMARY KEY CONSTRAINT flow_test_origins_reference CHECK (
        length(origin) = 43 AND origin NOT GLOB '*[^A-Za-z0-9_-]*' AND instr(origin, char(0)) = 0
    ),
    capture_id INTEGER NOT NULL UNIQUE REFERENCES flow_test_captures (id)
);

CREATE TRIGGER flow_test_origins_no_update BEFORE UPDATE ON flow_test_origins
BEGIN
    SELECT RAISE(ABORT, 'flow_test_origins is append-only');
END;

CREATE TRIGGER flow_test_origins_no_delete BEFORE DELETE ON flow_test_origins
BEGIN
    SELECT RAISE(ABORT, 'flow_test_origins is append-only');
END;

-- Historical rows have no known origin. Every new row must use an issued origin of its recorder and, for a human start, its task.
ALTER TABLE flow_tests ADD COLUMN origin TEXT REFERENCES flow_test_origins (origin);

CREATE UNIQUE INDEX flow_tests_origin_task ON flow_tests (origin, task_id);

CREATE TRIGGER flow_tests_origin_bound AFTER INSERT ON flow_tests
WHEN NOT EXISTS (
    SELECT 1 FROM flow_test_origins o
    JOIN flow_test_captures c ON c.id = o.capture_id
    WHERE o.origin = NEW.origin AND c.agent_id IS NEW.recorded_by_agent_id
      AND c.human IS NEW.recorded_by_human AND (c.task_id IS NULL OR c.task_id = NEW.task_id)
)
BEGIN
    SELECT RAISE(ABORT, 'flow_tests_origin_bound');
END;

-- A notice answers a particular set of finished work even if a reopen and another completion share its millisecond.
CREATE TABLE flow_test_notices (
    task_id INTEGER NOT NULL REFERENCES tasks (id),
    completion_id INTEGER REFERENCES completions (id),
    UNIQUE (task_id, completion_id)
);

CREATE UNIQUE INDEX flow_test_notices_without_completion ON flow_test_notices (task_id) WHERE completion_id IS NULL;

CREATE TRIGGER flow_test_notices_no_update BEFORE UPDATE ON flow_test_notices
BEGIN
    SELECT RAISE(ABORT, 'flow_test_notices is append-only');
END;

CREATE TRIGGER flow_test_notices_no_delete BEFORE DELETE ON flow_test_notices
BEGIN
    SELECT RAISE(ABORT, 'flow_test_notices is append-only');
END;
