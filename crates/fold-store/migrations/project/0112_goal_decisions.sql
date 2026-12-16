-- A sealed draft is not a request for approval. Only an explicit submission starts review.
CREATE TABLE goal_submissions (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    submitted_by TEXT NOT NULL CONSTRAINT goal_submissions_actor_present CHECK (trim(submitted_by) <> ''),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version)
);

CREATE TRIGGER goal_submissions_ready BEFORE INSERT ON goal_submissions
WHEN NEW.version <> (SELECT MAX(version) FROM goal_versions WHERE goal_id = NEW.goal_id)
    OR NOT EXISTS (SELECT 1 FROM goal_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version AND required = 1)
    OR NOT EXISTS (SELECT 1 FROM milestone_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_submissions_ready');
END;

CREATE TABLE goal_decisions (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    action TEXT NOT NULL CONSTRAINT goal_decisions_action_values CHECK (action IN ('approve', 'return')),
    decided_by TEXT NOT NULL CONSTRAINT goal_decisions_human CHECK (decided_by GLOB 'human:?*' AND trim(substr(decided_by, 7)) <> ''),
    created_at INTEGER NOT NULL,
    reason TEXT,
    CONSTRAINT goal_decisions_reason CHECK (
        (action = 'approve' AND reason IS NULL) OR
        (reason IS NOT NULL AND instr(reason, char(0)) = 0 AND trim(reason, char(9, 10, 11, 12, 13, 32)) <> '')
    ),
    PRIMARY KEY (goal_id, version),
    UNIQUE (goal_id, version, action),
    FOREIGN KEY (goal_id, version) REFERENCES goal_submissions (goal_id, version)
);

CREATE TRIGGER goal_decisions_latest BEFORE INSERT ON goal_decisions
WHEN NEW.version <> (SELECT MAX(version) FROM goal_versions WHERE goal_id = NEW.goal_id)
BEGIN
    SELECT RAISE(ABORT, 'goal_decisions_latest');
END;

-- The highest approved version stays active through replacement drafts, submissions and returns.
CREATE INDEX goal_decisions_approved ON goal_decisions (goal_id, version) WHERE action = 'approve';

-- Two people can receive the same decision. Their request keys refer to the one actual decision,
-- never to a second vote. A null action refers to the submission itself.
CREATE TABLE goal_review_receipts (
    actor TEXT NOT NULL CONSTRAINT goal_review_receipts_actor_present CHECK (trim(actor) <> ''),
    request_key TEXT NOT NULL CONSTRAINT goal_review_receipts_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    action TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (actor, request_key),
    FOREIGN KEY (goal_id, version) REFERENCES goal_submissions (goal_id, version),
    FOREIGN KEY (goal_id, version, action) REFERENCES goal_decisions (goal_id, version, action)
);

-- Drafts carry their own receipts. Each actor has one key space across all goal commands.
CREATE TRIGGER goal_versions_unused_key BEFORE INSERT ON goal_versions
WHEN EXISTS (SELECT 1 FROM goal_review_receipts WHERE actor = NEW.created_by AND request_key = NEW.request_key)
BEGIN
    SELECT RAISE(ABORT, 'goal_versions_unused_key');
END;

CREATE TRIGGER goal_review_receipts_unused_key BEFORE INSERT ON goal_review_receipts
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE created_by = NEW.actor AND request_key = NEW.request_key)
BEGIN
    SELECT RAISE(ABORT, 'goal_review_receipts_unused_key');
END;

CREATE TRIGGER goal_submissions_no_update BEFORE UPDATE ON goal_submissions
BEGIN
    SELECT RAISE(ABORT, 'goal_submissions is append-only');
END;

CREATE TRIGGER goal_submissions_no_delete BEFORE DELETE ON goal_submissions
BEGIN
    SELECT RAISE(ABORT, 'goal_submissions is append-only');
END;

CREATE TRIGGER goal_decisions_no_update BEFORE UPDATE ON goal_decisions
BEGIN
    SELECT RAISE(ABORT, 'goal_decisions is append-only');
END;

CREATE TRIGGER goal_decisions_no_delete BEFORE DELETE ON goal_decisions
BEGIN
    SELECT RAISE(ABORT, 'goal_decisions is append-only');
END;

CREATE TRIGGER goal_review_receipts_no_update BEFORE UPDATE ON goal_review_receipts
BEGIN
    SELECT RAISE(ABORT, 'goal_review_receipts is append-only');
END;

CREATE TRIGGER goal_review_receipts_no_delete BEFORE DELETE ON goal_review_receipts
BEGIN
    SELECT RAISE(ABORT, 'goal_review_receipts is append-only');
END;
