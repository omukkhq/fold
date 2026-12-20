-- The complete command, not the current contents of a mutable draft, is the subject
-- of the decision. Keep the source name even when a returned draft is discarded.
CREATE TABLE plan_candidates (
    name TEXT NOT NULL CONSTRAINT plan_candidates_name_valid CHECK (
        length(name) BETWEEN 1 AND 80 AND name NOT GLOB '*[^A-Za-z0-9_-]*' AND instr(name, char(0)) = 0
    ),
    version INTEGER NOT NULL CONSTRAINT plan_candidates_version_range CHECK (version BETWEEN 1 AND 4294967295),
    summary TEXT NOT NULL CONSTRAINT plan_candidates_summary_present CHECK (trim(summary, char(9, 10, 11, 12, 13, 32)) <> ''),
    author TEXT NOT NULL CONSTRAINT plan_candidates_author_present CHECK (trim(author) <> ''),
    created_at INTEGER NOT NULL,
    source_draft TEXT,
    goal_id INTEGER,
    goal_version INTEGER,
    goal_action TEXT NOT NULL DEFAULT 'approve' CONSTRAINT plan_candidates_approved_only CHECK (goal_action = 'approve'),
    milestone_key TEXT,
    expected_plan_revision INTEGER CONSTRAINT plan_candidates_revision_range CHECK (expected_plan_revision BETWEEN 0 AND 4294967294),
    command TEXT NOT NULL CONSTRAINT plan_candidates_command_valid CHECK (
        json_valid(command) AND json_type(command) = 'array' AND json_array_length(command) BETWEEN 1 AND 1000
    ),
    review_all INTEGER NOT NULL CONSTRAINT plan_candidates_review_flag CHECK (review_all IN (0, 1)),
    request_key TEXT NOT NULL CONSTRAINT plan_candidates_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    thread INTEGER REFERENCES messages (number),
    supplied_thread INTEGER NOT NULL DEFAULT 0 CONSTRAINT plan_candidates_supplied_thread CHECK (
        supplied_thread = 0 OR (supplied_thread = 1 AND thread IS NOT NULL)
    ),
    CONSTRAINT plan_candidates_complete_scope CHECK (
        (goal_id IS NULL AND goal_version IS NULL AND milestone_key IS NULL AND expected_plan_revision IS NULL)
        OR (goal_id IS NOT NULL AND goal_version IS NOT NULL AND milestone_key IS NOT NULL AND expected_plan_revision IS NOT NULL)
    ),
    FOREIGN KEY (goal_id, goal_version, goal_action) REFERENCES goal_decisions (goal_id, version, action),
    FOREIGN KEY (goal_id, goal_version, milestone_key) REFERENCES milestone_versions (goal_id, version, key),
    PRIMARY KEY (name, version),
    UNIQUE (author, request_key)
);

CREATE INDEX plan_candidates_milestone ON plan_candidates (goal_id, milestone_key, name, version);
CREATE INDEX plan_candidates_source ON plan_candidates (source_draft, name, version) WHERE source_draft IS NOT NULL;

CREATE TRIGGER plan_candidates_successor BEFORE INSERT ON plan_candidates
WHEN NEW.version <> (SELECT COALESCE(MAX(version), 0) + 1 FROM plan_candidates WHERE name = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates_successor');
END;

CREATE TRIGGER plan_candidates_source_draft BEFORE INSERT ON plan_candidates
WHEN NEW.source_draft IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM task_plans WHERE name = NEW.source_draft AND state = 'drafting'
)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates_source_draft');
END;

-- Only an accepted milestone plan advances the revision. The public milestone
-- number is stable across goal versions; a stand-alone plan has no revision.
CREATE TABLE plan_decisions (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    action TEXT NOT NULL CONSTRAINT plan_decisions_action_values CHECK (
        action IN ('approve_and_publish', 'request_changes', 'terminal_consent')
    ),
    actor TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    reason TEXT,
    milestone_number INTEGER REFERENCES milestones (number),
    expected_plan_revision INTEGER,
    CONSTRAINT plan_decisions_reason_present CHECK (
        (reason IS NULL AND action = 'approve_and_publish') OR
        (reason IS NOT NULL AND trim(reason, char(9, 10, 11, 12, 13, 32)) <> '')
    ),
    CONSTRAINT plan_decisions_actor_kind CHECK (
        (action = 'terminal_consent' AND milestone_number IS NOT NULL)
        OR (action <> 'terminal_consent' AND actor GLOB 'human:?*')
    ),
    CONSTRAINT plan_decisions_revision_pair CHECK ((milestone_number IS NULL) = (expected_plan_revision IS NULL)),
    PRIMARY KEY (name, version),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version),
    UNIQUE (milestone_number, expected_plan_revision)
);

-- Like task_plan_tasks, keep the public number even after a task is deleted.
-- Insert the mapping before its decision. The deferred FK and sealing trigger
-- make it impossible to commit a partial receipt or add tasks after approval.
CREATE TABLE plan_candidate_tasks (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    position INTEGER NOT NULL CONSTRAINT plan_candidate_tasks_position_positive CHECK (position >= 1),
    key TEXT NOT NULL CONSTRAINT plan_candidate_tasks_key_present CHECK (key <> ''),
    task_number INTEGER NOT NULL UNIQUE CONSTRAINT plan_candidate_tasks_number_range CHECK (task_number BETWEEN 1 AND 4294967295),
    PRIMARY KEY (name, version, position),
    UNIQUE (name, version, key),
    FOREIGN KEY (name, version) REFERENCES plan_decisions (name, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TRIGGER plan_candidate_tasks_sealed BEFORE INSERT ON plan_candidate_tasks
WHEN EXISTS (SELECT 1 FROM plan_decisions WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_tasks_sealed');
END;

CREATE TRIGGER plan_candidate_tasks_existing BEFORE INSERT ON plan_candidate_tasks
WHEN NOT EXISTS (SELECT 1 FROM tasks WHERE number = NEW.task_number)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_tasks_existing');
END;

CREATE TRIGGER plan_decisions_latest BEFORE INSERT ON plan_decisions
WHEN NEW.version <> (SELECT MAX(version) FROM plan_candidates WHERE name = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_latest');
END;

CREATE TRIGGER plan_decisions_scope BEFORE INSERT ON plan_decisions
WHEN NOT EXISTS (
    SELECT 1 FROM plan_candidates c
    LEFT JOIN milestones m ON m.goal_id = c.goal_id AND m.key = c.milestone_key
    WHERE c.name = NEW.name AND c.version = NEW.version
      AND (NEW.action <> 'terminal_consent' OR NEW.actor = c.author)
      AND (
        (NEW.action = 'request_changes' AND NEW.milestone_number IS NULL)
        OR (NEW.action <> 'request_changes' AND NEW.milestone_number IS m.number
            AND NEW.expected_plan_revision IS c.expected_plan_revision)
      )
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_scope');
END;

CREATE TRIGGER plan_decisions_successor BEFORE INSERT ON plan_decisions
WHEN NEW.milestone_number IS NOT NULL AND NEW.expected_plan_revision <> (
    SELECT COALESCE(MAX(expected_plan_revision) + 1, 0) FROM plan_decisions WHERE milestone_number = NEW.milestone_number
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_successor');
END;

CREATE TRIGGER plan_decisions_mapping BEFORE INSERT ON plan_decisions
WHEN (SELECT COUNT(*) FROM plan_candidate_tasks WHERE name = NEW.name AND version = NEW.version)
        <> CASE WHEN NEW.action = 'request_changes' THEN 0
                ELSE (SELECT json_array_length(command) FROM plan_candidates WHERE name = NEW.name AND version = NEW.version) END
    OR (NEW.action <> 'request_changes' AND EXISTS (
        SELECT 1 FROM plan_candidates c CROSS JOIN json_each(c.command) item
        LEFT JOIN plan_candidate_tasks t ON t.name = c.name AND t.version = c.version AND t.position = item.key + 1
        WHERE c.name = NEW.name AND c.version = NEW.version
          AND (t.key IS NULL OR t.key IS NOT json_extract(item.value, '$.key'))
    ))
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_mapping');
END;

CREATE TRIGGER plan_candidates_no_update BEFORE UPDATE ON plan_candidates
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates is append-only');
END;

CREATE TRIGGER plan_candidates_no_delete BEFORE DELETE ON plan_candidates
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates is append-only');
END;

CREATE TRIGGER plan_decisions_no_update BEFORE UPDATE ON plan_decisions
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions is append-only');
END;

CREATE TRIGGER plan_decisions_no_delete BEFORE DELETE ON plan_decisions
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions is append-only');
END;

CREATE TRIGGER plan_candidate_tasks_no_update BEFORE UPDATE ON plan_candidate_tasks
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_tasks is append-only');
END;

CREATE TRIGGER plan_candidate_tasks_no_delete BEFORE DELETE ON plan_candidate_tasks
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_tasks is append-only');
END;
