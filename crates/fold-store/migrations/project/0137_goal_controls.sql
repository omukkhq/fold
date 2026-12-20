-- A person's pause, resume and cancellation of a goal, in the order they happened. The control belongs to the goal, not to a version, so the approval of a newer version keeps a pause. The latest row decides the goal's control: a pause holds new starts of its work until a resume, and a cancellation releases the goal's tasks to normal tasks, while its milestone receipts stay as its history. `version` is the active approved version the person saw. `preview_digest` names the impact a cancellation's person confirmed.
CREATE TABLE goal_controls (
    id INTEGER PRIMARY KEY,
    goal_id INTEGER NOT NULL REFERENCES goals (id),
    action TEXT NOT NULL CONSTRAINT goal_controls_action_values CHECK (action IN ('pause', 'resume', 'cancel')),
    version INTEGER NOT NULL CONSTRAINT goal_controls_version_range CHECK (version BETWEEN 1 AND 4294967295),
    actor TEXT NOT NULL CONSTRAINT goal_controls_human CHECK (actor GLOB 'human:?*' AND trim(substr(actor, 7)) <> ''),
    reason TEXT NOT NULL CONSTRAINT goal_controls_reason_present CHECK (
        trim(reason, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(reason, char(0)) = 0 AND length(reason) <= 1000
    ),
    request_key TEXT NOT NULL CONSTRAINT goal_controls_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    preview_digest TEXT CONSTRAINT goal_controls_digest_of_cancel CHECK (
        (action = 'cancel') = (preview_digest IS NOT NULL)
        AND (preview_digest IS NULL OR (length(preview_digest) = 64 AND preview_digest NOT GLOB '*[^0-9a-f]*'))
    ),
    created_at INTEGER NOT NULL,
    FOREIGN KEY (goal_id, version) REFERENCES goal_decisions (goal_id, version),
    UNIQUE (actor, request_key)
);

CREATE INDEX goal_controls_latest ON goal_controls (goal_id, id);

-- A pause needs a goal that runs, a resume a paused goal, and nothing follows a cancellation.
CREATE TRIGGER goal_controls_order BEFORE INSERT ON goal_controls
WHEN CASE NEW.action
    WHEN 'pause' THEN COALESCE((SELECT action FROM goal_controls WHERE goal_id = NEW.goal_id ORDER BY id DESC LIMIT 1), 'resume') <> 'resume'
    WHEN 'resume' THEN COALESCE((SELECT action FROM goal_controls WHERE goal_id = NEW.goal_id ORDER BY id DESC LIMIT 1), 'resume') <> 'pause'
    ELSE COALESCE((SELECT action FROM goal_controls WHERE goal_id = NEW.goal_id ORDER BY id DESC LIMIT 1), 'resume') = 'cancel'
END
BEGIN
    SELECT RAISE(ABORT, 'goal_controls_order');
END;

-- Only an approved version is controlled; the version must be the goal's active one when the person acts.
CREATE TRIGGER goal_controls_active_version BEFORE INSERT ON goal_controls
WHEN NEW.version <> COALESCE((SELECT MAX(version) FROM goal_decisions WHERE goal_id = NEW.goal_id AND action = 'approve'), 0)
BEGIN
    SELECT RAISE(ABORT, 'goal_controls_active_version');
END;

-- A cancelled goal publishes no further plan or amendment, however it was decided.
CREATE TRIGGER plan_decisions_goal_cancelled BEFORE INSERT ON plan_decisions
WHEN NEW.milestone_number IS NOT NULL AND NEW.action <> 'request_changes' AND (
    SELECT c.action FROM goal_controls c JOIN milestones m ON m.goal_id = c.goal_id
    WHERE m.number = NEW.milestone_number ORDER BY c.id DESC LIMIT 1
) = 'cancel'
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_goal_cancelled');
END;

CREATE TRIGGER goal_controls_no_update BEFORE UPDATE ON goal_controls
BEGIN
    SELECT RAISE(ABORT, 'goal_controls is append-only');
END;

CREATE TRIGGER goal_controls_no_delete BEFORE DELETE ON goal_controls
BEGIN
    SELECT RAISE(ABORT, 'goal_controls is append-only');
END;

-- A queued start that runs a stopped task worker again in its own session instead of a new one: a person's resume of a goal queues one for each task worker that the goal's pause stopped, so the workers wait for free places in the order they had.
ALTER TABLE worker_start_queue ADD COLUMN resumes_session INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_start_queue_resumes_session_values CHECK (
    resumes_session IN (0, 1) AND (resumes_session = 0 OR (role = 'task_worker' AND name IS NOT NULL))
);

DROP TRIGGER worker_start_queue_ends_once;

-- A queued start keeps its starter, place, work and session; while it waits a merge may raise its priority and replace its model or instructions; it ends once.
CREATE TRIGGER worker_start_queue_ends_once BEFORE UPDATE ON worker_start_queue
WHEN OLD.ended_at IS NOT NULL
    OR NEW.id IS NOT OLD.id
    OR NEW.role IS NOT OLD.role
    OR NEW.area_id IS NOT OLD.area_id
    OR NEW.name IS NOT OLD.name
    OR NEW.review_plan_id IS NOT OLD.review_plan_id
    OR NEW.queued_by IS NOT OLD.queued_by
    OR NEW.queued_at IS NOT OLD.queued_at
    OR NEW.priority < OLD.priority
    OR NEW.resumes_session IS NOT OLD.resumes_session
BEGIN
    SELECT RAISE(ABORT, 'a queued worker start only ends, once');
END;

-- The pause or cancellation of a goal that stopped this task worker. A row a goal's pause stopped runs again only through the queued start that the goal's resume writes for it, and a row a cancellation stopped only through a person's or a lead's own start; no resume that fold owes it starts it before then. Every start of the row clears it, and a cancellation moves its pause's marks to itself.
ALTER TABLE worker_processes ADD COLUMN goal_stop_id INTEGER REFERENCES goal_controls (id) CONSTRAINT worker_processes_goal_stop_ended CHECK (
    goal_stop_id IS NULL OR (role = 'task_worker' AND state IN ('stopping', 'stopped', 'failed'))
);

CREATE INDEX worker_processes_goal_stop ON worker_processes (goal_stop_id) WHERE goal_stop_id IS NOT NULL;
