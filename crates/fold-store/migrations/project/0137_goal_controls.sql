-- A person's pause, resume and cancellation of a goal, in the order they happened. The control belongs to the goal, not to a version, so the approval of a newer version keeps a pause. The latest row decides the goal's control: a pause holds new starts of its work until a resume, and a cancellation holds them for good. `version` is the active approved version the person saw. `preview_digest` names the impact a cancellation's person confirmed.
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
