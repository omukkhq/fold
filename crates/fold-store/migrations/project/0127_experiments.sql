-- A human's test of one launch setting of one role: control and treatment are the two values the role's workers launch with. Only one experiment of a role runs at a time, so one variable changes at a time. It runs until a human decides it; the decision records whether the owner adopts the treatment and never changes the project's config.
CREATE TABLE experiments (
    id INTEGER PRIMARY KEY,
    number INTEGER NOT NULL UNIQUE CHECK (number > 0),
    role TEXT NOT NULL CHECK (role IN ('task_worker', 'reviewer')),
    variable TEXT NOT NULL CHECK (variable IN ('advisor', 'effort', 'cache_ttl', 'assignment_summary', 'prompt')),
    control TEXT NOT NULL CHECK (length(CAST(control AS BLOB)) BETWEEN 1 AND 128),
    treatment TEXT NOT NULL CHECK (length(CAST(treatment AS BLOB)) BETWEEN 1 AND 128),
    -- The tasks each arm needs before the report compares the arms.
    min_tasks INTEGER NOT NULL CHECK (min_tasks >= 1),
    state TEXT NOT NULL CHECK (state IN ('running', 'decided')),
    decision TEXT CHECK (decision IN ('adopt', 'reject')),
    decided_by TEXT CHECK (decided_by <> ''),
    reason TEXT CHECK (trim(reason) <> ''),
    started_by TEXT NOT NULL CHECK (started_by <> ''),
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    CONSTRAINT experiments_two_values CHECK (control <> treatment),
    CONSTRAINT experiments_decision_when_decided CHECK (
        (state = 'decided') = (decision IS NOT NULL)
        AND (decision IS NULL) = (decided_by IS NULL)
        AND (decision IS NULL) = (reason IS NULL)
    ),
    CONSTRAINT experiments_ended_unless_running CHECK ((state = 'running') = (ended_at IS NULL))
) STRICT;

CREATE UNIQUE INDEX experiments_one_running_per_role ON experiments (role) WHERE state = 'running';

CREATE TRIGGER experiments_no_delete BEFORE DELETE ON experiments
BEGIN
    SELECT RAISE(ABORT, 'experiments are kept, also a negative result');
END;

CREATE TRIGGER experiments_fixed BEFORE UPDATE ON experiments
WHEN OLD.state = 'decided'
    OR NEW.number IS NOT OLD.number OR NEW.role IS NOT OLD.role OR NEW.variable IS NOT OLD.variable
    OR NEW.control IS NOT OLD.control OR NEW.treatment IS NOT OLD.treatment
    OR NEW.min_tasks IS NOT OLD.min_tasks OR NEW.started_by IS NOT OLD.started_by
    OR NEW.started_at IS NOT OLD.started_at
BEGIN
    SELECT RAISE(ABORT, 'experiments change only from running to decided');
END;

-- The arm of one task in one experiment, assigned at the first launch of the task's worker and kept. The stratum is what the alternation and the report match on: the area, the task's kind and human review mark, and the runtime and model of that launch.
CREATE TABLE experiment_arms (
    id INTEGER PRIMARY KEY,
    experiment_id INTEGER NOT NULL REFERENCES experiments (id),
    task_id INTEGER NOT NULL REFERENCES tasks (id),
    arm TEXT NOT NULL CHECK (arm IN ('control', 'treatment')),
    area_id INTEGER REFERENCES areas (id),
    task_kind TEXT NOT NULL CHECK (length(task_kind) BETWEEN 1 AND 32),
    human_review INTEGER NOT NULL CHECK (human_review IN (0, 1)),
    runtime TEXT NOT NULL CHECK (runtime IN ('claude', 'omp')),
    model TEXT CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    assigned_at INTEGER NOT NULL,
    UNIQUE (experiment_id, task_id)
) STRICT;

CREATE INDEX experiment_arms_stratum ON experiment_arms (experiment_id, area_id, task_kind, human_review, runtime, model);

CREATE TRIGGER experiment_arms_no_update BEFORE UPDATE ON experiment_arms
BEGIN
    SELECT RAISE(ABORT, 'experiment_arms is append-only');
END;

CREATE TRIGGER experiment_arms_no_delete BEFORE DELETE ON experiment_arms
BEGIN
    SELECT RAISE(ABORT, 'experiment_arms is append-only');
END;

-- A decided experiment changes no launch, so it takes no new task.
CREATE TRIGGER experiment_arms_only_while_running BEFORE INSERT ON experiment_arms
WHEN (SELECT state FROM experiments WHERE id = NEW.experiment_id) IS NOT 'running'
BEGIN
    SELECT RAISE(ABORT, 'an experiment takes arms only while it runs');
END;

-- The arm a launch ran in, NULL outside every experiment, and the blake3 of the prompt file the launch wrote, NULL for a launch that writes none, so a turn joins to its arm and the exact prompt it ran with.
ALTER TABLE worker_session_routes ADD COLUMN experiment_arm_id INTEGER REFERENCES experiment_arms (id);
ALTER TABLE worker_session_routes ADD COLUMN prompt_fingerprint TEXT
    CONSTRAINT worker_session_routes_prompt_fingerprint CHECK (
        length(prompt_fingerprint) = 64 AND prompt_fingerprint NOT GLOB '*[^0-9a-f]*'
    );

CREATE INDEX worker_session_routes_arm ON worker_session_routes (experiment_arm_id) WHERE experiment_arm_id IS NOT NULL;
