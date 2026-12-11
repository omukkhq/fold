-- A feature parent is a parent whose acceptance is a whole user flow: it completes by its children only after a flow test passed on the newest main.
ALTER TABLE tasks ADD COLUMN feature INTEGER NOT NULL DEFAULT 0 CONSTRAINT tasks_feature_flag CHECK (feature IN (0, 1));

-- One run of a feature parent's user flow on the local preview stack: the main agent or a human records it, and the newest test by row id decides whether the parent may complete.
CREATE TABLE flow_tests (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks (id),
    passed INTEGER NOT NULL CONSTRAINT flow_tests_passed_flag CHECK (passed IN (0, 1)),
    evidence TEXT NOT NULL CONSTRAINT flow_tests_evidence_present CHECK (trim(evidence, ' ' || char(9) || char(10) || char(13)) <> ''),
    recorded_by_agent_id INTEGER REFERENCES agents (id),
    recorded_by_human TEXT CONSTRAINT flow_tests_human_present CHECK (recorded_by_human <> ''),
    created_at INTEGER NOT NULL,
    CONSTRAINT flow_tests_exactly_one_actor CHECK ((recorded_by_agent_id IS NULL) <> (recorded_by_human IS NULL))
);

CREATE INDEX flow_tests_task ON flow_tests (task_id);

CREATE INDEX flow_tests_agent ON flow_tests (recorded_by_agent_id);

-- Only a feature parent takes a flow test.
CREATE TRIGGER flow_tests_feature_task BEFORE INSERT ON flow_tests
WHEN (SELECT feature FROM tasks WHERE id = NEW.task_id) IS NOT 1
BEGIN
    SELECT RAISE(ABORT, 'flow_tests_feature_task');
END;

CREATE TRIGGER flow_tests_no_update BEFORE UPDATE ON flow_tests
BEGIN
    SELECT RAISE(ABORT, 'flow_tests is append-only');
END;

CREATE TRIGGER flow_tests_no_delete BEFORE DELETE ON flow_tests
BEGIN
    SELECT RAISE(ABORT, 'flow_tests is append-only');
END;
