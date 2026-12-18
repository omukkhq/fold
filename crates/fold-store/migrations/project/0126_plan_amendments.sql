-- A milestone revision can also be a narrow amendment of published work or the adoption of existing tasks, and main can publish one under a person's delegation. SQLite cannot change a CHECK in place, so `plan_candidates` and `plan_decisions` are made again with their rows, indexes and triggers. `plan_candidate_tasks`, `worker_turns` and `criterion_evidence_owned` name them and wait for the commit for their foreign key checks. Each table is made again under its own name rather than renamed, so the triggers of other tables that name it stay valid. The insert triggers are made after the rows are copied back, because a historical row need not pass a rule that held only when it was written, such as a draft that has since left `drafting`.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE plan_candidates_copy AS SELECT * FROM plan_candidates ORDER BY rowid;
CREATE TABLE plan_decisions_copy AS SELECT * FROM plan_decisions ORDER BY rowid;

DROP TABLE plan_decisions;
DROP TABLE plan_candidates;

-- The complete command, not the current contents of a mutable draft, is the subject
-- of the decision. Keep the source name even when a returned draft is discarded.
-- An amendment names each task of its command in exactly one operation, and an
-- adoption creates no task: it names existing tasks in its operations only.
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
        json_valid(command) AND json_type(command) = 'array' AND json_array_length(command) BETWEEN 0 AND 1000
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
    kind TEXT NOT NULL DEFAULT 'plan' CONSTRAINT plan_candidates_kind_values CHECK (kind IN ('plan', 'amendment', 'adoption')),
    reason TEXT CONSTRAINT plan_candidates_reason_valid CHECK (
        reason IS NULL OR (
            trim(reason, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(reason, char(0)) = 0 AND length(reason) <= 2000
        )
    ),
    CONSTRAINT plan_candidates_complete_scope CHECK (
        (goal_id IS NULL AND goal_version IS NULL AND milestone_key IS NULL AND expected_plan_revision IS NULL)
        OR (goal_id IS NOT NULL AND goal_version IS NOT NULL AND milestone_key IS NOT NULL AND expected_plan_revision IS NOT NULL)
    ),
    CONSTRAINT plan_candidates_kind_shape CHECK (
        (kind = 'plan' AND json_array_length(command) >= 1)
        OR (kind <> 'plan' AND goal_id IS NOT NULL AND reason IS NOT NULL)
    ),
    CONSTRAINT plan_candidates_adoption_creates_nothing CHECK (kind <> 'adoption' OR json_array_length(command) = 0),
    FOREIGN KEY (goal_id, goal_version, goal_action) REFERENCES goal_decisions (goal_id, version, action),
    FOREIGN KEY (goal_id, goal_version, milestone_key) REFERENCES milestone_versions (goal_id, version, key),
    PRIMARY KEY (name, version),
    UNIQUE (author, request_key)
);

INSERT INTO plan_candidates (
    name, version, summary, author, created_at, source_draft, goal_id, goal_version, goal_action, milestone_key,
    expected_plan_revision, command, review_all, request_key, thread, supplied_thread
)
SELECT name, version, summary, author, created_at, source_draft, goal_id, goal_version, goal_action, milestone_key,
       expected_plan_revision, command, review_all, request_key, thread, supplied_thread
FROM plan_candidates_copy ORDER BY rowid;

-- Only an accepted milestone plan advances the revision. The public milestone
-- number is stable across goal versions; a stand-alone plan has no revision.
-- A delegated decision is main's own publication under the granted terms whose
-- digest it names; its reason says why the change fits them.
CREATE TABLE plan_decisions (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    action TEXT NOT NULL CONSTRAINT plan_decisions_action_values CHECK (
        action IN ('approve_and_publish', 'request_changes', 'terminal_consent', 'delegated')
    ),
    actor TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    reason TEXT,
    milestone_number INTEGER REFERENCES milestones (number),
    expected_plan_revision INTEGER,
    delegation_digest TEXT,
    CONSTRAINT plan_decisions_reason_present CHECK (
        (reason IS NULL AND action = 'approve_and_publish') OR
        (reason IS NOT NULL AND trim(reason, char(9, 10, 11, 12, 13, 32)) <> '')
    ),
    CONSTRAINT plan_decisions_actor_kind CHECK (
        (action IN ('terminal_consent', 'delegated') AND milestone_number IS NOT NULL)
        OR (action NOT IN ('terminal_consent', 'delegated') AND actor GLOB 'human:?*')
    ),
    CONSTRAINT plan_decisions_revision_pair CHECK ((milestone_number IS NULL) = (expected_plan_revision IS NULL)),
    CONSTRAINT plan_decisions_delegation_digest CHECK ((action = 'delegated') = (delegation_digest IS NOT NULL)),
    PRIMARY KEY (name, version),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version),
    UNIQUE (milestone_number, expected_plan_revision)
);

INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision)
SELECT name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision
FROM plan_decisions_copy ORDER BY rowid;

DROP TABLE plan_decisions_copy;
DROP TABLE plan_candidates_copy;

CREATE INDEX plan_candidates_milestone ON plan_candidates (goal_id, milestone_key, name, version);
CREATE INDEX plan_candidates_source ON plan_candidates (source_draft, name, version) WHERE source_draft IS NOT NULL;

-- One row per changed fact, in the order the author gave them. A split names one
-- new child per row. A retry is about a failure, not a task: the latest failed
-- evidence of a criterion, or the newest failed flow test of a feature parent.
-- Task numbers are kept as written, also after a task is deleted.
CREATE TABLE plan_operations (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    position INTEGER NOT NULL CONSTRAINT plan_operations_position_positive CHECK (position >= 1),
    op TEXT NOT NULL CONSTRAINT plan_operations_op_values CHECK (op IN ('split', 'order', 'add_prerequisite', 'retry', 'adopt')),
    task_number INTEGER CONSTRAINT plan_operations_task_range CHECK (task_number BETWEEN 1 AND 4294967295),
    needs_number INTEGER CONSTRAINT plan_operations_needs_range CHECK (needs_number BETWEEN 1 AND 4294967295),
    new_key TEXT CONSTRAINT plan_operations_new_key_present CHECK (new_key <> ''),
    criterion_key TEXT CONSTRAINT plan_operations_criterion_present CHECK (criterion_key <> ''),
    evidence_number INTEGER CONSTRAINT plan_operations_evidence_range CHECK (evidence_number BETWEEN 1 AND 4294967295),
    flow_task_number INTEGER CONSTRAINT plan_operations_flow_range CHECK (flow_task_number BETWEEN 1 AND 4294967295),
    CONSTRAINT plan_operations_shape CHECK (
        (op = 'split' AND task_number IS NOT NULL AND new_key IS NOT NULL AND needs_number IS NULL
            AND criterion_key IS NULL AND evidence_number IS NULL AND flow_task_number IS NULL)
        OR (op = 'order' AND task_number IS NOT NULL AND needs_number IS NOT NULL AND new_key IS NULL
            AND criterion_key IS NULL AND evidence_number IS NULL AND flow_task_number IS NULL)
        OR (op = 'add_prerequisite' AND task_number IS NOT NULL AND (needs_number IS NULL) <> (new_key IS NULL)
            AND criterion_key IS NULL AND evidence_number IS NULL AND flow_task_number IS NULL)
        OR (op = 'retry' AND task_number IS NULL AND new_key IS NOT NULL AND needs_number IS NULL AND (
            (criterion_key IS NOT NULL AND evidence_number IS NOT NULL AND flow_task_number IS NULL)
            OR (criterion_key IS NULL AND evidence_number IS NULL AND flow_task_number IS NOT NULL)
        ))
        OR (op = 'adopt' AND task_number IS NOT NULL AND needs_number IS NULL AND new_key IS NULL
            AND criterion_key IS NULL AND evidence_number IS NULL AND flow_task_number IS NULL)
    ),
    CONSTRAINT plan_operations_no_self_edge CHECK (needs_number IS NULL OR needs_number <> task_number),
    PRIMARY KEY (name, version, position),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version) DEFERRABLE INITIALLY DEFERRED
);

-- The criteria of its goal version that a revision serves.
CREATE TABLE plan_candidate_criteria (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    criterion_key TEXT NOT NULL,
    PRIMARY KEY (name, version, criterion_key),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version) DEFERRABLE INITIALLY DEFERRED
);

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

-- The operations are inserted before their candidate. A plan has none; an amendment
-- names every new task of its command in exactly one operation and adopts nothing;
-- an adoption only adopts.
CREATE TRIGGER plan_candidates_operations BEFORE INSERT ON plan_candidates
WHEN (NEW.kind = 'plan') = EXISTS (SELECT 1 FROM plan_operations WHERE name = NEW.name AND version = NEW.version)
    OR (SELECT COUNT(*) FROM plan_operations WHERE name = NEW.name AND version = NEW.version)
        <> (SELECT COALESCE(MAX(position), 0) FROM plan_operations WHERE name = NEW.name AND version = NEW.version)
    OR (NEW.kind = 'adoption' AND EXISTS (
        SELECT 1 FROM plan_operations WHERE name = NEW.name AND version = NEW.version AND op <> 'adopt'
    ))
    OR (NEW.kind = 'amendment' AND EXISTS (
        SELECT 1 FROM plan_operations WHERE name = NEW.name AND version = NEW.version AND op = 'adopt'
    ))
    OR EXISTS (
        SELECT 1 FROM plan_operations o WHERE o.name = NEW.name AND o.version = NEW.version AND o.new_key IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM json_each(NEW.command) item WHERE json_extract(item.value, '$.key') = o.new_key)
    )
    OR (NEW.kind = 'amendment' AND EXISTS (
        SELECT 1 FROM json_each(NEW.command) item
        WHERE (SELECT COUNT(*) FROM plan_operations o WHERE o.name = NEW.name AND o.version = NEW.version
               AND o.new_key = json_extract(item.value, '$.key')) <> 1
    ))
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates_operations');
END;

CREATE TRIGGER plan_candidates_criteria BEFORE INSERT ON plan_candidates
WHEN EXISTS (
    SELECT 1 FROM plan_candidate_criteria k WHERE k.name = NEW.name AND k.version = NEW.version
      AND NOT EXISTS (
          SELECT 1 FROM goal_criteria g WHERE g.goal_id = NEW.goal_id AND g.version = NEW.goal_version AND g.key = k.criterion_key
      )
)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidates_criteria');
END;

CREATE TRIGGER plan_operations_sealed BEFORE INSERT ON plan_operations
WHEN EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'plan_operations_sealed');
END;

CREATE TRIGGER plan_candidate_criteria_sealed BEFORE INSERT ON plan_candidate_criteria
WHEN EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_criteria_sealed');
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
      AND (NEW.action NOT IN ('terminal_consent', 'delegated') OR NEW.actor = c.author)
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

-- A publication maps each task of its command, by key and in order; an adoption
-- maps each adopted task at the position of its operation.
CREATE TRIGGER plan_decisions_mapping BEFORE INSERT ON plan_decisions
WHEN (SELECT COUNT(*) FROM plan_candidate_tasks WHERE name = NEW.name AND version = NEW.version)
        <> CASE WHEN NEW.action = 'request_changes' THEN 0
                ELSE (SELECT CASE c.kind
                          WHEN 'adoption' THEN (SELECT COUNT(*) FROM plan_operations WHERE name = c.name AND version = c.version)
                          ELSE json_array_length(c.command) END
                      FROM plan_candidates c WHERE c.name = NEW.name AND c.version = NEW.version) END
    OR (NEW.action <> 'request_changes' AND EXISTS (
        SELECT 1 FROM plan_candidates c CROSS JOIN json_each(c.command) item
        LEFT JOIN plan_candidate_tasks t ON t.name = c.name AND t.version = c.version AND t.position = item.key + 1
        WHERE c.name = NEW.name AND c.version = NEW.version
          AND (t.key IS NULL OR t.key IS NOT json_extract(item.value, '$.key'))
    ))
    OR (NEW.action <> 'request_changes' AND EXISTS (
        SELECT 1 FROM plan_operations o
        LEFT JOIN plan_candidate_tasks t ON t.name = o.name AND t.version = o.version AND t.position = o.position
        WHERE o.name = NEW.name AND o.version = NEW.version AND o.op = 'adopt' AND t.task_number IS NOT o.task_number
    ))
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_mapping');
END;

CREATE TRIGGER plan_decisions_unachieved BEFORE INSERT ON plan_decisions
WHEN NEW.milestone_number IS NOT NULL AND EXISTS (
    SELECT 1 FROM plan_candidates c JOIN goal_outcomes o ON o.goal_id = c.goal_id AND o.version = c.goal_version
    WHERE c.name = NEW.name AND c.version = NEW.version
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_unachieved');
END;

-- A delegated publication stays inside the exact terms a person granted for the
-- active goal version, while they are neither withdrawn nor expired. Publish covers
-- only the first plan of a milestone; an adoption always needs a person.
CREATE TRIGGER plan_decisions_delegated BEFORE INSERT ON plan_decisions
WHEN NEW.action = 'delegated' AND NOT EXISTS (
    SELECT 1 FROM plan_candidates c
    JOIN goal_delegations d ON d.goal_id = c.goal_id AND d.version = c.goal_version
    JOIN goal_delegation_grants g ON g.goal_id = d.goal_id AND g.version = d.version AND g.digest = d.digest
    WHERE c.name = NEW.name AND c.version = NEW.version
      AND NEW.delegation_digest = d.digest
      AND NOT EXISTS (SELECT 1 FROM goal_delegation_revocations r WHERE r.goal_id = d.goal_id AND r.version = d.version)
      AND (d.expires_at IS NULL OR d.expires_at > NEW.created_at)
      AND c.goal_version = (SELECT MAX(version) FROM goal_decisions WHERE goal_id = c.goal_id AND action = 'approve')
      AND c.kind <> 'adoption'
      AND json_array_length(c.command) <= d.max_tasks_per_revision
      AND (
          SELECT COUNT(*) FROM plan_decisions prior
          JOIN plan_candidates pc ON pc.name = prior.name AND pc.version = prior.version
          WHERE prior.action = 'delegated' AND pc.goal_id = c.goal_id AND pc.goal_version = c.goal_version
      ) < d.max_revisions
      AND NOT EXISTS (
          SELECT 1 FROM plan_operations o WHERE o.name = c.name AND o.version = c.version
            AND CASE o.op
                WHEN 'split' THEN d.op_split
                WHEN 'order' THEN d.op_order
                WHEN 'add_prerequisite' THEN d.op_add_prerequisite
                WHEN 'retry' THEN d.op_retry
                ELSE 0 END = 0
      )
      AND (c.kind <> 'plan' OR (d.op_publish = 1 AND c.expected_plan_revision = 0))
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_delegated');
END;

-- Retries are counted per failure subject: the criterion of a failed evidence, or
-- the feature parent of a failed flow test. This decision's own retries count too.
CREATE TRIGGER plan_decisions_retry_limit BEFORE INSERT ON plan_decisions
WHEN NEW.action = 'delegated' AND EXISTS (
    SELECT 1 FROM plan_candidates c
    JOIN goal_delegations d ON d.goal_id = c.goal_id AND d.version = c.goal_version
    JOIN plan_operations o ON o.name = c.name AND o.version = c.version AND o.op = 'retry'
    WHERE c.name = NEW.name AND c.version = NEW.version
      AND (
          SELECT COUNT(*) FROM plan_operations p
          JOIN plan_candidates pc ON pc.name = p.name AND pc.version = p.version
          LEFT JOIN plan_decisions pd ON pd.name = p.name AND pd.version = p.version
          WHERE p.op = 'retry' AND pc.goal_id = c.goal_id AND pc.goal_version = c.goal_version
            AND p.criterion_key IS o.criterion_key AND p.flow_task_number IS o.flow_task_number
            AND (pd.action = 'delegated' OR (p.name = c.name AND p.version = c.version))
      ) > d.max_retries
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_retry_limit');
END;

CREATE TRIGGER plan_decisions_adoption_human BEFORE INSERT ON plan_decisions
WHEN NEW.action NOT IN ('approve_and_publish', 'request_changes') AND EXISTS (
    SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version AND kind = 'adoption'
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_adoption_human');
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

CREATE TRIGGER plan_operations_no_update BEFORE UPDATE ON plan_operations
BEGIN
    SELECT RAISE(ABORT, 'plan_operations is append-only');
END;

CREATE TRIGGER plan_operations_no_delete BEFORE DELETE ON plan_operations
BEGIN
    SELECT RAISE(ABORT, 'plan_operations is append-only');
END;

CREATE TRIGGER plan_candidate_criteria_no_update BEFORE UPDATE ON plan_candidate_criteria
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_criteria is append-only');
END;

CREATE TRIGGER plan_candidate_criteria_no_delete BEFORE DELETE ON plan_candidate_criteria
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_criteria is append-only');
END;
